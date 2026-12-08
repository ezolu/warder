# One Organisation, with Members in four fixed Roles

A binary built on the core can hold many Organisations; ADR 0017 says which of these rules then change.

An installation has exactly one **Organisation**, made at first-run setup together with its first Owner. Every table that holds the Organisation's data carries its id, and creating a second Organisation is refused.

A **User** is a person's sign-in; a **Member** is that User's place in the Organisation, with one **Role**. They are kept apart so a person's credentials and their access each have one home. A User gives their name at first-run setup or when accepting an Invitation, and can change it. Removing a Member also deletes their User. Their name stays on what they did, marked as a former Member.

**Roles.** Four, fixed, each applying to every Project:

| | Owner | Admin | Contributor | Viewer |
|---|---|---|---|---|
| Read Issues, Logs, Cron Monitors and the Dashboard, and search them | ✓ | ✓ | ✓ | ✓ |
| See the list of Members, with their names, email addresses and Roles | ✓ | ✓ | ✓ | ✓ |
| Set their own notification preferences (ADR 0023) | ✓ | ✓ | ✓ | ✓ |
| Resolve, Mute and Label Issues; save searches | ✓ | ✓ | ✓ | – |
| Create Projects, change their settings, rotate and revoke DSNs, archive a Project | ✓ | ✓ | – | – |
| Manage Channels, Alert rules and Cron Monitors | ✓ | ✓ | – | – |
| Invite and remove Members below Owner, and change their Roles | ✓ | ✓ | – | – |
| See open Invitations and which Members use 2FA | ✓ | ✓ | – | – |
| Delete a Project, make or remove Owners, change Organisation settings | ✓ | – | – | – |
| Run the installation, as its Operator (ADR 0018) | ✓ | – | – | – |

Every Member sees every Project. A Role change takes effect on the Member's next request.

**Owners.** There may be several. An Owner makes another Member Owner and may then step down. The last Owner cannot leave, be removed or be demoted. Any other Member may leave.

**Invitations.** An Owner or Admin invites one email address with a Role; an Admin cannot invite an Owner. The Invitation is bound to that address, can be used once, expires after 7 days, and can be resent or revoked. When the installation's SMTP is set, the link is emailed and never shown on screen; without SMTP, the inviter is shown the link to pass on.

**Password reset.** A User asks for a reset by email; the link works once, for one hour, and the answer is the same whether or not the address exists. A reset ends all of that User's sessions. Without SMTP there is no self-service reset, only recovery from the server (ADR 0011).

**Changing an email address.** A User enters their password, with a 2FA code if they use 2FA, and then opens a link sent to the new address. The change takes effect only then, and the old address is told. Without SMTP it is not offered, because nothing could prove the new address.

**2FA.** TOTP, with ten single-use recovery codes. An Owner may require 2FA for every Member: a Member without it is sent to set it up at their next request and can do nothing else until they have. An Owner may turn off any Member's 2FA; an Admin, that of Members below Owner.

**Removal.** Removing a Member ends all their sessions at once.

## Considered Options

- **One admin flag, everyone else equal**, as Warder's predecessor had. Anyone could rotate a DSN or change Alert rules, and nobody could be removed.
- **Teams that decide which Projects a Member sees.** More to set up and explain; the Dashboard is one page for everyone. Limiting a Project to listed Members was also left out: it can come later as its own decision.
- **"Member" as the name of a Role**, as Sentry does. Then "Admins remove Members" is ambiguous; the Role is Contributor instead.
- **Removing Members who have not set up 2FA when it becomes required**, as Sentry does. Sending them to set it up keeps the Organisation intact and has the same effect.
- **Showing the Invitation link even when it is emailed.** It would put a working sign-up link on the inviter's screen for no gain.

## Consequences

- Single sign-on, an audit log and assigning Issues to Members are not part of this decision.
- Every page and action checks the Member's Role on the server; templates only hide what the Role cannot do.
