# Sextant

Sextant is a native [Signal](https://www.whispersystems.org/) client
for [Sailfish OS](https://sailfishos.org/), forked from
[Whisperfish](https://gitlab.com/whisperfish/whisperfish). The user interface
is heavily based on the jolla-messages application written by Jolla Ltd.

Sextant has plenty of features these days and is in a mostly usable state.
For general Whisperfish development discussion (this fork has no channel of
its own), Whisperfish's Matrix room is
([#whisperfish:rubdos.be](https://matrix.to/#/#whisperfish:rubdos.be))
or Libera.Chat (#whisperfish).

Sextant is not currently published anywhere; build it from source, see
[Building Sextant](#building-sextant) below.

Please mind that Sextant, like the Whisperfish codebase it is built on, is
still in *beta condition*, which means that certain things do not work and
other things may make the application crash. You've been warned.

## Project Status

This project started from a now outdated Go-based SailfishOS client for
Signal. Whisperfish 0.6 and onwards, of which Sextant is a fork, is a
complete rewrite, and uses
[libsignal-client](https://github.com/signalapp/libsignal-client)
instead. This means we aim for better maintainability.

Sextant keeps its own, separate data directory, so it will not read or
interfere with an existing Whisperfish install on the same device:

- `.local/share/io.github.defecador/harbour-sextant` contains all your data.
- `.config/io.github.defecador/harbour-sextant` contains the app's configuration.

## Features

- [x] Registration
- [ ] Contact Discovery
- [x] Direct messages
- [x] Group messages
- [ ] Editing messages
- [x] Sealed sending
- [x] Storing conversations
- [x] Sending attachments
- [x] Taking a photo as an attachment
- [ ] Taking a video as an attachment
- [x] Encrypted identity and session store
- [x] Encrypted message store
- [x] Advanced user settings
- [x] Multi-Device support (links with Signal Desktop)
- [ ] Encrypted local attachment store
- [x] Archiving conversations
- [x] Muting conversations
- [ ] Voice calls
- [ ] Video calls

Please search this repository's
[issue tracker](https://github.com/defecador/harbour-sextant/issues) before
filing any bug report or feature request.

## Translations

Sextant inherits Whisperfish's i18n translations and uses
[Text ID Based Translations](http://doc.qt.io/qt-5/linguist-id-based-i18n.html).
Strings specific to Sextant (its own name and branding) are not yet
translated.

## Building Sextant

Compiling Sextant (often) requires a newer Rust toolchain that Sailfish OS provides.
Please see [Building from source](doc/building-from-source.md) for instructions.

## Database

Sextant uses SQLCipher to store its data. SQLCipher is essentially SQLite with encryption features.
Entering a password when registering makes the database encrypted,
without a password it's just a plain SQLite database.

During development it's often handy to have a database or schema at hand.
If you don't want to mess with your Sextant database, or even a copy of it,
you can create a plain SQLite database with `create-database.sh`.

## Troubleshooting

Sextant connects to Signal using Websockets. For a better user
experience try adjusting the power settings on your Jolla to disable
late suspend. This should keep the network interfaces up and allow
Sextant to maintain websocket connections even when the device is in
"sleep". This could potentially impact your battery life depending on
your usage. Otherwise every time your device goes into deep sleep, the
Websocket connection is broken and you may not receive messages until
the next time the OS wakes up and Sextant reconnects.

To disable late suspend and enable "early suspend" run:

    mcetool --set-suspend-policy=early

See here for more information.

1. <https://together.jolla.com/question/55056/dynamic-pm-in-jolla/>
2. <http://talk.maemo.org/showpost.php?p=1401956&postcount=29>
3. <https://sailfishos.org/wiki/Sailfish_OS_Cheat_Sheet#Blocking_Device_Suspend>

## License

Sextant is a fork of Whisperfish and inherits its license and the copyright
notices below unchanged; no attempt is made here to restate or alter them.

Before Whisperfish 0.6.0-alpha.1, "the Rust port", Whisperfish was
licensed under the GNU General Public License. Since Whisperfish
0.6.0-alpha.1, Whisperfish links to AGPLv3 code, and as such is a
combined work as meant under clause 13 of the GPLv3.

The original GPLv3 licensed code that is still contained in this
repository, still falls under GPLv3, as per the copyright of Andrew E.
Bruno. This is the original license statement:

Copyright (C) 2016-2018 Andrew E. Bruno

Whisperfish is free software: you can redistribute it and/or modify it
under the terms of the GNU General Public License as published by the
Free Software Foundation, either version 3 of the License, or (at your
option) any later version.

This program is distributed in the hope that it will be useful, but
WITHOUT ANY WARRANTY; without even the implied warranty of
MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE. See the GNU General
Public License for more details.

You should have received a copy of the GNU General Public License along
with this program. If not, see \<<http://www.gnu.org/licenses/>\>.

This is the license statement since 2019, since Whisperfish
0.6.0-alpha.1.

Copyright (C) 2019-2020 Ruben De Smet, Markus Törnqvist

Whisperfish is free software: you can redistribute it and/or modify it
under the terms of the GNU Affero General Public License as published by
the Free Software Foundation, either version 3 of the License, or (at
your option) any later version.

Whisperfish is distributed in the hope that it will be useful, but
WITHOUT ANY WARRANTY; without even the implied warranty of
MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE. See the GNU Affero
General Public License for more details.

You should have received a copy of the GNU Affero General Public License
along with this program. If not, see
\<<https://www.gnu.org/licenses/>\>.
