# Warder glossary

The terms of Warder, one per entry, with the words to avoid for each. Added as they are settled.

## Sources

**Project**:
One application, or one part of one such as its front end, whose errors and Logs are tracked together.
_Avoid_: app, service (in this sense)

**Archived Project**:
A Project that takes no new data and can only be read, until an Owner or Admin unarchives it. Its data still expires.
_Avoid_: disabled, paused or inactive Project

**Pending deletion**:
The state of a deleted Project until it is purged, during which an Owner can restore it.
_Avoid_: trash, soft-deleted, grace period

**Purge**:
Removing a deleted Project and everything it owns for good.
_Avoid_: hard delete, wipe, expire (that is data reaching its Retention period)

**DSN**:
The connection string that an application's Sentry SDK uses to send data to one Project. It carries the Project's public key.
_Avoid_: API key, token

**Release**:
A version of a Project's code, as the SDK reports it.
_Avoid_: version, build, deploy

**Environment**:
Where a Release runs, such as `production` or `staging`.
_Avoid_: stage, env

## Errors

**Event**:
One error report sent by an SDK.
_Avoid_: occurrence, crash report, error (as a noun for the report)

**Issue**:
A group of Events with the same cause, or the failures of a Cron Monitor in one Environment. Grouping decides which Events belong together. An Issue is what people triage, resolve and mute.
_Avoid_: error group, problem, ticket

**Grouping**:
The rule that decides which Issue an Event belongs to.
_Avoid_: dedup, clustering

**Fingerprint**:
A value an application sets on an Event to override Grouping.

**Regression**:
An Event that arrives for a resolved Issue and reopens it. For the Issue of a Cron Monitor, it is a failure that does.
_Avoid_: recurrence

**Regressed Issue**:
An Issue that had at least one Regression in a given period. However many Regressions it had, it counts once.
_Avoid_: regression (when counting Issues)

**Mute**:
Stopping notifications for an Issue, either forever, until a set time, or until it passes a set volume.
_Avoid_: ignore, snooze, archive

**Tag**:
A key and value on an Event, used to filter Issues and break them down.
_Avoid_: label (for Event data)

## Logs

**Log**:
One structured log record sent by an SDK. It has a severity, a message and Attributes.
_Avoid_: log line, log entry, log event (Event means an error report)

**Error Log**:
A Log with severity error or fatal.
_Avoid_: error (that word means an Event)

**Log pattern**:
The Logs written from the same message template.
_Avoid_: log group, log issue

**Attribute**:
A key with a typed value on a Log, including ones with many distinct values, such as a user or request id.
_Avoid_: field, metadata, label (for Log data)

## Scheduled jobs

**Cron Monitor**:
A scheduled job Warder expects to hear from, with its schedule and the record of its runs.
_Avoid_: Monitor, heartbeat, cron job (for the Cron Monitor itself)

**Check-in**:
One report from a run of a scheduled job to its Cron Monitor: started, succeeded or failed.
_Avoid_: ping, heartbeat

**Run**:
One time a scheduled job was due or ran, as its Cron Monitor records it.
_Avoid_: execution, job (for one run)

**Missed run**:
A Run that did not start within the time it may be late. It counts as a failure, unless it becomes a Late run.
_Avoid_: skipped run

**Late run**:
A Run that was missed and then started after all. How it ended decides whether it counts as a success.
_Avoid_: delayed run

**Extra run**:
A Run outside the schedule, such as one started by hand. Its result counts, but the next scheduled Run is still expected.
_Avoid_: manual run, unscheduled run

## Triage

**Label**:
A name a person assigns to an Issue or Log pattern to organise it.

## Notifications

**Alert rule**:
A Project setting that says which happenings notify whom, and through which Channels.
_Avoid_: notification rule, trigger

**Channel**:
One configured destination for notifications, such as an email address, a Slack webhook or a Telegram chat.
_Avoid_: integration, notifier, destination

**Paused Channel**:
A Channel that waits after a temporary failure, or because its provider or mail server asked for it. It goes on by itself.
_Avoid_: disabled, throttled or failing Channel

**Stopped Channel**:
A Channel that sends nothing because of an error, until an Owner or Admin resumes it.
_Avoid_: disabled, broken or dead Channel

**Notification**:
One message sent to a Channel.
_Avoid_: alert (as the message itself)

**Digest**:
One Notification that holds what waited for a Channel: the rest of an hour after its first three Notifications, or what waited while it was paused.
_Avoid_: summary, storm

**Recipient**:
Who an email Channel sends to: a Member, or another email address.
_Avoid_: subscriber, contact

**Confirmed address**:
An email address, not a Member's, whose reader has agreed to receive one Organisation's Notifications. Only an installation with many Organisations asks for this.
_Avoid_: verified address, opted-in address

## Overview

**Dashboard**:
The one page that summarises every Project's Issues, Regressions and Event volume, so anyone can see what needs attention first. It is the same for every user.
_Avoid_: home, overview, team dashboard

## Keeping data

**Retention period**:
How long Warder keeps a kind of data, such as Events or Logs, before it expires.
_Avoid_: TTL, history length

**Rate limit**:
The most Events a Project may send in a minute before Warder refuses the rest, set by an Owner or Admin.
_Avoid_: quota, throttle, cap (for this setting)

**Backlog**:
Data Warder has accepted but not yet processed, so it is safe but does not show on any page yet.
_Avoid_: spool, queue, buffer

**Set aside**:
What happens to accepted data that Warder repeatedly fails to process: it is kept apart for a few days, so the rest can go on.
_Avoid_: dead letter, quarantine, dropped

**Backup**:
A copy of everything Warder keeps, as it was at one moment, which `warder restore` puts back on the same server or another. A standalone server takes one every day.
_Avoid_: snapshot, dump, export

**Update**:
What a standalone server does every day if there is a new release: it takes a Backup, installs the release, and keeps it only if it starts and is well. Otherwise it goes back to the version before, with the data of the Backup and all that arrived after it.
_Avoid_: upgrade, rollout; rollback for going back (it is not a restore that an Operator chose)

**Stop list**:
The categories of data Warder tells SDKs to stop sending, because it does not store them.
_Avoid_: unsupported list, blocklist, denylist

## People

**Organisation**:
The company or group that runs Warder and owns its Projects. An installation has exactly one, made at first-run setup, unless a binary built on the core holds many; then each is in the address of its pages.
_Avoid_: account, tenant, workspace, team

**Closed Organisation**:
An Organisation that takes no data and whose pages are shut until it is opened again. Nothing in a self-hosted Warder closes one.
_Avoid_: disabled, suspended or archived Organisation

**User**:
A person who can sign in to Warder: a name, an email address, a password and, if set up, 2FA.
_Avoid_: account, login

**2FA**:
A second proof when a User signs in or confirms something: a code from an authenticator app, or a Recovery code. An Owner can require it of every Member.
_Avoid_: MFA, two-step verification, OTP

**Recovery code**:
One of ten codes that a User keeps for when they have lost their authenticator app. Each works once.
_Avoid_: backup code (a backup is of the server), recovery link (that is from `warder recover`)

**Setup code**:
What first-run setup asks for, so that only the Operator can create the Organisation. `warder setup-code` shows it until then.
_Avoid_: set-up token, invitation (that is for a Member)

**Member**:
A User's place in the Organisation, with one Role.
_Avoid_: user (for the membership), seat

**Role**:
What a Member may do across the whole Organisation: Owner, Admin, Contributor or Viewer.
_Avoid_: permission level, access level

**Owner**:
The Role that may do everything, including deleting Projects, making other Owners and changing Organisation settings. The Organisation always has at least one.

**Admin**:
The Role that runs Projects, Channels, Alert rules and Cron Monitors, and manages Members below Owner.

**Contributor**:
The Role that works Issues and Logs: resolves, mutes and labels Issues and saves searches.
_Avoid_: Member (that word means the membership), developer

**Viewer**:
The Role that reads everything a Contributor sees and changes nothing but their own notification preferences.
_Avoid_: read-only user, guest

**Operator**:
Someone who runs the installation: its self-health, server limits, email and backups. In a self-hosted Warder, every Owner is one.
_Avoid_: admin (Admin is a Role), superuser, host

**Installation key**:
The secret in the server's environment that encrypts what Warder must keep but not reveal, such as the SMTP password. It is never in the data directory or a Backup.
_Avoid_: master key, secret key (for the term; the setting is `SECRET_KEY_BASE`), DSN key

**Operator area**:
The pages only Operators may open, such as self-health and the server's settings, where they are kept apart from any Organisation. In a self-hosted Warder they are among the Organisation's own tabs.
_Avoid_: admin area, admin panel

**Invitation**:
An Owner's or Admin's offer to one email address to join the Organisation with a given Role.
_Avoid_: invite link (the link is how an Invitation is delivered)

## Building on Warder

**Extension**:
What another binary built on Warder's core passes to it, to answer the core's questions, add its own tables, pages, commands and jobs, and fill places in the core's pages: a menu at the top of the navigation, a banner, tabs and links.
_Avoid_: plugin, module, hook

**Outside call**:
A request from another server, such as an SDK or a payment provider, to an address that is registered as one. It has no session and needs no form token, and only its handler checks who sent it.
_Avoid_: webhook (that is what a Channel sends)
