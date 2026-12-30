# The installation key encrypts the SMTP password, and Warder runs without one

The SMTP password entered in Settings (ADR 0033) is encrypted with an **Installation key** before it is stored. The key is in the server's environment, never in the data directory, so a stolen Backup does not give away the password.

**The key** is `SECRET_KEY_BASE`, the name under which ONCE gives every application a value that it keeps for the application's life. It is only read from the environment, never as a flag, and needs at least 32 characters. The key that encrypts is derived from it for this one use, so that another use later gets another key. What is encrypted is bound to the setting it belongs to and cannot be moved to another.

**Where it comes from:**

- **ONCE** gives it already.
- **The installer** makes one for a new server, in `/etc/warder/warder.env`. On a server that has none it adds one, also during a daily Update. This is the one time that it changes that file after the first installation; it never replaces a key.
- **Any other container** gets it from whoever runs it. The self-hosting guide gives the command that makes one.

**Without a key Warder starts and does all it did.** Only the SMTP form is closed, and says how to add a key. A server that updates itself every day must not fail its Update because a new setting is missing.

**With another key**, such as on a new server after a restore, the password cannot be opened. Warder starts, email is off, and Settings and self-health ask for the password again. The old one is kept until a new one is saved, so putting the right key back brings email back.

**Nothing else is encrypted yet.** The secrets of Channels, 2FA and the certificate's private key are stored as before, and a Backup is still to be kept as safe as the server. The key and the way it is used are made so that they can follow.

## Considered Options

- **Store the password as Channels store theirs**, unencrypted. No key to look after, but this password can send email as the whole installation.
- **Refuse to start without a key.** Clear at once, but every server that updates itself would fail its next Update and go back.
- **A key in a file in the data directory.** Nobody would have to do anything, but each Backup would hold the key beside what it protects.
- **A name of our own for the key.** Under ONCE there would then be two, or one that its users have to add by hand.
- **Encrypt every secret now.** Data on running servers would have to be converted, and losing the key would then also shut out everyone who uses 2FA. That is a decision of its own.
- **A command that changes the key.** With one secret, changing the key and entering the password again does the same.

## Consequences

- The key has to be kept apart from the Backups. Losing it costs the SMTP password and nothing else.
- Whoever can read the server's environment and its data can read the password, as before.
- An Update that fails and goes back leaves the key in the file, where the version before ignores it.
