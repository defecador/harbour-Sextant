#!/usr/bin/python3
"""Copy conversation history from Whisperfish into Sextant.

Copies ONLY the message-side tables. Sextant keeps its own Signal protocol
state (identity_records, session_records, prekeys, signed_prekeys,
kyber_prekeys, sender_key_records), so its device identity is untouched and
the two clients never share a device ID.

Whisperfish's database is only ever READ. Both passwords are read with
getpass on this device - never echoed, never passed as command-line
arguments, never written to disk.

Run with --dry-run first.
"""
import binascii
import getpass
import hashlib
import os
import shutil
import subprocess
import sys
import tempfile
import time

HOME = os.path.expanduser("~")
WF = os.path.join(HOME, ".local/share/be.rubdos/harbour-whisperfish")
SX = os.path.join(HOME, ".local/share/io.github.defecador/harbour-sextant")
WF_DB = os.path.join(WF, "db/harbour-whisperfish.db")
SX_DB = os.path.join(SX, "db/harbour-sextant.db")

SCRYPT_N, SCRYPT_R, SCRYPT_P, KEYLEN = 1 << 14, 8, 1, 32

# Whisperfish pins SQLCipher 3.4 parameters; the 4.x CLI defaults differ and
# would make every correct key look wrong.
PRAGMAS = """PRAGMA cipher_page_size = 4096;
PRAGMA kdf_iter = 64000;
PRAGMA cipher_hmac_algorithm = HMAC_SHA1;
PRAGMA cipher_kdf_algorithm = PBKDF2_HMAC_SHA1;"""

# Foreign-key-safe order: parents before children.
# 'settings' is deliberately excluded - Sextant keeps its own app settings.
TABLES = [
    "recipients",
    "group_v1s", "group_v2s",
    "group_v1_members", "group_v2_members", "group_v2_banned_members",
    "group_v2_pending_members", "group_v2_requesting_members",
    "distribution_lists", "distribution_list_members",
    "sessions",
    "messages",
    "attachments",
    "reactions", "receipts", "calls",
    "stickers", "story_sends",
]

# These must NEVER be copied - they are Sextant's own Signal identity.
PROTOCOL_TABLES = {
    "identity_records", "session_records", "prekeys",
    "signed_prekeys", "kyber_prekeys", "sender_key_records",
}


def derive(password, salt):
    return binascii.hexlify(hashlib.scrypt(
        password.encode(), salt=salt, n=SCRYPT_N, r=SCRYPT_R, p=SCRYPT_P,
        dklen=KEYLEN, maxmem=256 * 1024 * 1024)).decode()


def sqlcipher(db, script):
    fd, path = tempfile.mkstemp(suffix=".sql")
    try:
        os.fchmod(fd, 0o600)
        with os.fdopen(fd, "w") as fh:
            fh.write(script)
        with open(path) as stdin:
            return subprocess.run(["sqlcipher", db], stdin=stdin,
                                  capture_output=True, text=True, timeout=600)
    finally:
        try:
            with open(path, "r+b") as fh:
                fh.write(b"\0" * os.path.getsize(path))
        except OSError:
            pass
        if os.path.exists(path):
            os.remove(path)


def unlock(db, salt_path, label):
    with open(salt_path, "rb") as fh:
        salt = fh.read()
    while True:
        pw = getpass.getpass("%s storage password (empty to abort): " % label)
        if pw == "":
            return None
        key = derive(pw, salt)
        del pw
        res = sqlcipher(db, 'PRAGMA key = "x\'%s\'";\n%s\nSELECT count(*) FROM sqlite_master;\n'
                        % (key, PRAGMAS))
        if "file is not a database" in (res.stdout + res.stderr):
            print("  not accepted - try again (nothing is locked)")
            continue
        print("  %s unlocked." % label)
        return key


def counts(db, key, tables):
    sql = 'PRAGMA key = "x\'%s\'";\n%s\n' % (key, PRAGMAS)
    for t in tables:
        sql += "SELECT '%-28s ' || count(*) FROM %s;\n" % (t, t)
    res = sqlcipher(db, sql)
    return res.stdout.strip()


def main():
    dry = "--dry-run" in sys.argv

    for p in (WF_DB, SX_DB):
        if not os.path.exists(p):
            print("Missing database: %s" % p)
            return 1

    running = subprocess.run(
        "ps -ef | grep 'bin/harbour-sextant' | grep -v grep | wc -l",
        shell=True, capture_output=True, text=True).stdout.strip()
    if running != "0" and not dry:
        print("Sextant is still running (%s processes)." % running)
        print("Stop it first, or its live process will overwrite what we copy.")
        return 1

    print("=== unlocking source: Whisperfish (read-only) ===")
    wf_key = unlock(WF_DB, os.path.join(WF, "db/salt"), "Whisperfish")
    if not wf_key:
        print("Aborted.")
        return 1

    print("\n=== unlocking target: Sextant ===")
    sx_key = unlock(SX_DB, os.path.join(SX, "db/salt"), "Sextant")
    if not sx_key:
        print("Aborted.")
        return 1

    # Schemas must match or INSERT..SELECT * will corrupt or fail.
    print("\n=== checking schema compatibility ===")
    mig_sql = ('PRAGMA key = "x\'%s\'";\n%s\n'
               "SELECT version FROM __diesel_schema_migrations "
               "ORDER BY version DESC LIMIT 1;\n")
    wf_mig = sqlcipher(WF_DB, mig_sql % (wf_key, PRAGMAS)).stdout.strip().splitlines()[-1:]
    sx_mig = sqlcipher(SX_DB, mig_sql % (sx_key, PRAGMAS)).stdout.strip().splitlines()[-1:]
    print("  whisperfish latest migration: %s" % (wf_mig or ["?"])[0])
    print("  sextant     latest migration: %s" % (sx_mig or ["?"])[0])
    if wf_mig != sx_mig:
        print("  MIGRATIONS DIFFER - aborting, a copy would corrupt the target.")
        return 1
    print("  match.")

    print("\n=== source (Whisperfish) ===")
    print(counts(WF_DB, wf_key, TABLES))
    print("\n=== target (Sextant) BEFORE ===")
    print(counts(SX_DB, sx_key, TABLES))

    if dry:
        print("\nDry run only. Nothing was modified.")
        return 0

    backup = SX_DB + ".before-import-%s" % time.strftime("%Y%m%d-%H%M%S")
    shutil.copy2(SX_DB, backup)
    print("\nTarget database backed up to:\n  %s" % backup)

    # Rewrite stored absolute attachment paths to Sextant's directories.
    old_dir = os.path.join(WF, "storage")
    new_dir = os.path.join(SX, "storage")

    # Two things that went wrong the first time:
    #  * cipher_page_size/kdf_iter/etc. apply only to `main`. An ATTACHed
    #    database uses the GLOBAL defaults, so it must be configured with the
    #    cipher_default_* variants BEFORE the ATTACH, or it reads as garbage.
    #  * the sqlcipher CLI does not stop on error by default, so the DELETEs
    #    ran and committed even though every INSERT had failed. `.bail on`
    #    aborts at the first error, leaving the transaction uncommitted.
    script = ".bail on\n"
    script += "PRAGMA cipher_default_page_size = 4096;\n"
    script += "PRAGMA cipher_default_kdf_iter = 64000;\n"
    script += "PRAGMA cipher_default_hmac_algorithm = HMAC_SHA1;\n"
    script += "PRAGMA cipher_default_kdf_algorithm = PBKDF2_HMAC_SHA1;\n"
    script += 'PRAGMA key = "x\'%s\'";\n' % sx_key
    script += "SELECT count(*) FROM main.sqlite_master;\n"
    script += "ATTACH DATABASE '%s' AS src KEY \"x'%s'\";\n" % (WF_DB, wf_key)
    # Prove the source really decrypted before deleting anything in the target.
    script += "SELECT count(*) FROM src.messages;\n"
    script += "PRAGMA foreign_keys = OFF;\nBEGIN;\n"
    for t in reversed(TABLES):          # children first when clearing
        script += "DELETE FROM main.%s;\n" % t
    for t in TABLES:                    # parents first when inserting
        script += "INSERT INTO main.%s SELECT * FROM src.%s;\n" % (t, t)
    script += ("UPDATE main.attachments SET attachment_path = "
               "replace(attachment_path, '%s', '%s') WHERE attachment_path IS NOT NULL;\n"
               % (old_dir, new_dir))
    script += ("UPDATE main.attachments SET transfer_file_path = "
               "replace(transfer_file_path, '%s', '%s') WHERE transfer_file_path IS NOT NULL;\n"
               % (old_dir, new_dir))
    script += "COMMIT;\nDETACH DATABASE src;\n"
    script += "PRAGMA foreign_key_check;\n"

    print("\n=== copying %d tables ===" % len(TABLES))
    res = sqlcipher(SX_DB, script)
    err = (res.stdout + res.stderr).strip()
    if "Error" in err or res.returncode != 0:
        print("FAILED (with .bail on, nothing was committed):\n%s" % err[:2000])
        print("\nRestoring the target automatically...")
        shutil.copy2(backup, SX_DB)
        print("  restored from %s" % backup)
        return 1
    if err:
        print("  foreign_key_check output (empty is good):\n%s" % err[:1000])

    # Copy attachment and avatar files across.
    for sub in ("attachments", "avatars"):
        src_d, dst_d = os.path.join(WF, "storage", sub), os.path.join(SX, "storage", sub)
        if not os.path.isdir(src_d):
            continue
        os.makedirs(dst_d, exist_ok=True)
        n = 0
        for name in os.listdir(src_d):
            s = os.path.join(src_d, name)
            if os.path.isfile(s):
                shutil.copy2(s, os.path.join(dst_d, name))
                n += 1
        print("  copied %d file(s) into storage/%s" % (n, sub))

    print("\n=== target (Sextant) AFTER ===")
    print(counts(SX_DB, sx_key, TABLES))
    print("\nDone. Start Sextant and check the conversation list.")
    print("If anything looks wrong, restore with:\n  cp '%s' '%s'" % (backup, SX_DB))
    return 0


if __name__ == "__main__":
    sys.exit(main())
