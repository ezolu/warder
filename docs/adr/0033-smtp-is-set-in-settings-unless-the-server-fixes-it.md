# SMTP is set in Settings, unless the server fixes it

The installation's SMTP server could only be set in the environment, so changing it took a shell on the server and a restart. An Operator can now set it on the Settings page: the host, port, security, user name, password and sender. This changes ADR 0018 in one point: SMTP is still the Operator's, and is now also a setting of the pages.

**Who.** Only an Operator sees or changes it. In Warder's own binary every Owner is one, so it is under the Organisation's Settings. With many Organisations (ADR 0017) it is in the Operator area, and no Organisation sees it.

**The environment wins, as a whole.** If any of the settings for email is in the environment, all of them are taken from there, and what was saved on the page is kept but not used. Settings then shows the server's values without the password, read-only, with "Set by your server's operator". The two are never mixed: a host from one and a password from the other would send a password to the wrong server. An installation that has them in the environment today changes nothing.

**Saving** applies at once, without a restart. Emails that wait go through the new server. The password is encrypted (ADR 0034) and never shown again. Changing the host, port, security or user name asks for the password again, so that nobody can send a saved password to a server of their own. "Turn off email" removes the settings and the password.

**Send a test email** goes to the Operator who presses it, also when the environment sets SMTP. If it fails, the page says at which step, with the codes of the mail server's answer and never its text, which can repeat a password.

**Which servers.** Any host, on a private network too, without listing it as ADR 0025 asks for Channels: only whoever runs the installation can enter one, and many run a mail server nearby. As before, a password is never sent unencrypted.

**While email is off**, Settings and the page for Invitations say so and link to the form. First-run setup does not ask for SMTP.

## Considered Options

- **The environment only**, as before. Safe and simple, but whoever sees that an email failed cannot fix it where they see it.
- **The page wins over the environment.** An Operator who fixes SMTP in the server's settings could have it changed behind their back, and would look for the cause in the wrong place.
- **Copy the environment's values into the database at the first start.** Later changes in the environment would then do nothing.
- **Ask during first-run setup.** One more thing to have at hand before Warder can be seen at all, and it works without email.
- **Only listed private hosts**, as for Channels. It would send the Operator back to the environment for the commonest server of a self-hoster.

## Consequences

- The mailer takes its server from settings that can change while it runs, and not once at the start.
- To move from the environment to the page, remove the settings from the environment, restart, and enter them in Settings. Email is off in between.
- A Backup holds the settings, with the password encrypted.
