#!/usr/bin/python3
"""Verify the Whisperfish storage password and report what's in the database.

Runs entirely on the phone. The password is read with getpass (not echoed, not
stored, never passed as a command-line argument so it can't show up in `ps`).
The derived key is written to a 0600 temp SQL file only for as long as sqlcipher
needs it, then overwritten and removed.
"""
import binascii
import getpass
import hashlib
import os
import subprocess
import sys
import tempfile

HOME = os.path.expanduser("~")
WF = os.path.join(HOME, ".local/share/be.rubdos/harbour-whisperfish")
DB = os.path.join(WF, "db/harbour-whisperfish.db")
SALT = os.path.join(WF, "db/salt")

# Matches whisperfish-store/src/store/encryption.rs:
#   scrypt::Params::new(14, 8, 1), 32-byte database key
SCRYPT_N, SCRYPT_R, SCRYPT_P, KEYLEN = 1 << 14, 8, 1, 32


def derive(password: str, salt: bytes) -> str:
    key = hashlib.scrypt(
        password.encode(), salt=salt, n=SCRYPT_N, r=SCRYPT_R, p=SCRYPT_P,
        dklen=KEYLEN, maxmem=256 * 1024 * 1024,
    )
    return binascii.hexlify(key).decode()


# Whisperfish pins SQLCipher 3.4 parameters (whisperfish-store/src/store.rs).
# The sqlcipher 4.x CLI defaults to kdf_iter=256000 and SHA-512, so without
# these every key looks wrong ("file is not a database"). Order matters:
# PRAGMA key first, then the cipher settings.
CIPHER_PRAGMAS = """PRAGMA cipher_page_size = 4096;
PRAGMA kdf_iter = 64000;
PRAGMA cipher_hmac_algorithm = HMAC_SHA1;
PRAGMA cipher_kdf_algorithm = PBKDF2_HMAC_SHA1;"""


def run_sql(db: str, key_hex: str, sql: str):
    fd, path = tempfile.mkstemp(suffix=".sql")
    try:
        os.fchmod(fd, 0o600)
        with os.fdopen(fd, "w") as fh:
            fh.write('PRAGMA key = "x\'%s\'";\n%s\n%s\n'
                     % (key_hex, CIPHER_PRAGMAS, sql))
        return subprocess.run(
            ["sqlcipher", db], stdin=open(path),
            capture_output=True, text=True, timeout=120,
        )
    finally:
        try:
            with open(path, "r+b") as fh:
                fh.write(b"\0" * os.path.getsize(path))
        except OSError:
            pass
        os.path.exists(path) and os.remove(path)


def main() -> int:
    if not os.path.exists(DB):
        print("Whisperfish database not found at %s" % DB)
        return 1

    with open(SALT, "rb") as fh:
        salt = fh.read()
    print("Salt is %d bytes. Enter the Whisperfish storage password." % len(salt))
    print("(Nothing is echoed; the password is not saved or transmitted.)")

    # No lockout exists: SQLCipher just fails to decrypt. Re-run freely.
    while True:
        password = getpass.getpass("Storage password (empty to give up): ")
        if password == "":
            print("Cancelled. Nothing was changed.")
            return 1
        key_hex = derive(password, salt)
        del password

        res = run_sql(DB, key_hex, "SELECT count(*) FROM sqlite_master;")
        if "file is not a database" in (res.stdout + res.stderr):
            print("  not accepted - try again (no limit, nothing is locked)")
            continue

        print("\n*** PASSWORD CORRECT — database opened ***\n")
        counts = run_sql(DB, key_hex, """
SELECT 'messages      ' || count(*) FROM messages;
SELECT 'conversations ' || count(*) FROM sessions;
SELECT 'recipients    ' || count(*) FROM recipients;
SELECT 'attachments   ' || count(*) FROM attachments;
SELECT 'reactions     ' || count(*) FROM reactions;
SELECT 'receipts      ' || count(*) FROM receipts;
""")
        print(counts.stdout.strip() or counts.stderr.strip())
        print("\nProtocol tables (these stay behind, Sextant keeps its own):")
        proto = run_sql(DB, key_hex, """
SELECT '  ' || name FROM sqlite_master WHERE type='table'
  AND name IN ('identity_records','session_records','prekeys',
               'signed_prekeys','kyber_prekeys','sender_key_records');
""")
        print(proto.stdout.strip() or "  (none found in this database)")
        return 0

    print("Too many wrong attempts.")
    return 1


if __name__ == "__main__":
    sys.exit(main())
