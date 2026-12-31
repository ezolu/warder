# Self-hosting Warder

Warder is one program with one data directory. It takes Events, Logs and Check-ins from the Sentry SDKs that your applications use already: you only change their DSN. It fits a server with 1 CPU and 512 MB of memory.

There are two ways to run it:

- [The installer](#installing) sets it up as a service on a Linux server with systemd, without Docker. Warder then serves TLS, updates itself and takes backups.
- [The image for ONCE](#installing-with-once) is for a server that runs several applications in Docker, where ONCE does those three.

Then: [the setup code](#the-setup-code), [the Installation key](#the-installation-key), [updates](#updates), [settings](#settings), [running it behind a proxy](#behind-a-proxy), and [backups and recovery](#backups-and-recovery).

## Installing

You need a Linux server, amd64 or arm64, with systemd and curl, as most have. To serve TLS by itself, Warder needs ports 80 and 443 of the server, and a name in DNS that leads there before you install it. Then run, with that name:

```sh
curl -fsSL https://github.com/ezolu/warder/releases/latest/download/install.sh | BASE_URL=https://errors.example.com sh
```

It asks for `sudo` if you are not root. There is no Docker. The installer:

- downloads the binary for the server's processor from the latest release, and checks it against the release's `SHA256SUMS`: a binary that does not match changes nothing;
- installs it as `/usr/local/lib/warder/warder`, with the command `warder` beside your other commands;
- creates the user `warder`, and the service `warder.service`, which runs as that user in a sandbox: it may bind ports 80 and 443 and write its data directory, `/var/lib/warder`, and nothing else;
- writes the settings that you gave it to `/etc/warder/warder.env`, with a new [Installation key](#the-installation-key), starts the service and waits until it listens.

At the end it prints the address and a setup code. Open the address and enter the code there to create your Organisation and become its Owner. See [The setup code](#the-setup-code).

The installer takes any setting below in the same way, such as `SMTP_ADDRESS`, but only the first time, except the Installation key. Later, change them in `/etc/warder/warder.env` and run `sudo systemctl restart warder`. It also takes `WARDER_VERSION`, to install a release other than the latest, such as `v1.2.0` (never a pre-release, such as `v1.2.0-rc.1`), and `WARDER_RELEASES`, another place with releases in GitHub's layout.

**Running it again** installs the latest release, if it is another than the one that runs, and mends whatever else of the installation was changed. The settings and the data stay as they are, but for an [Installation key](#the-installation-key) if there is none, and if nothing changed, the service is not even restarted. Another release is installed as an update is, below: after a backup, and the version before comes back if the new one fails. It waits while an update is under way. Warder also updates itself, as below.

**Checking a release by hand.** Each release has the binaries, `install.sh`, `SHA256SUMS` with the checksum of every other file, and `THIRD-PARTY-NOTICES.txt` with the licences of the code that the binaries hold. To check the installer before you run it:

```sh
curl -fsSLO https://github.com/ezolu/warder/releases/latest/download/install.sh
curl -fsSLO https://github.com/ezolu/warder/releases/latest/download/SHA256SUMS
sha256sum --check --ignore-missing SHA256SUMS && BASE_URL=https://errors.example.com sh install.sh
```

**Uninstalling** stops the service and removes the program, and keeps the data and the settings, so that installing it again goes on with them:

```sh
sudo sh /usr/local/lib/warder/install.sh --uninstall
```

To remove the data, the settings and the user too, add `--remove-data`. Take a backup first if you may want the data again.

## Installing with ONCE

[ONCE](https://github.com/basecamp/once) runs applications as Docker images, several on one server, and gives them TLS, updates and backups. Each release of Warder has an image for it, for amd64 and arm64, with the same binary as the release. With a name in DNS that leads to the server:

```sh
once deploy ghcr.io/ezolu/warder:latest --host errors.example.com
```

Or choose to enter an image in `once`, and enter `ghcr.io/ezolu/warder:latest`. Then print the setup code, open the address and enter the code there:

```sh
once exec errors.example.com warder setup-code
```

The image serves plain HTTP on port 80 behind ONCE's proxy, keeps all its data in ONCE's volume, which it sees as `/storage`, and runs as a user of its own, `10001`. ONCE sets `BASE_URL`, and the [Installation key](#the-installation-key), which it makes for each application and keeps. The image trusts no proxy, so behind ONCE's proxy every client looks like the proxy to an Extension's pages, unless `TRUSTED_PROXIES` names the Docker network that the proxy connects from, such as `--env TRUSTED_PROXIES=172.16.0.0/12`. So that ONCE does each only once, Warder serves no TLS there, takes no daily backups of its own, and does not update itself; this guide's sections about those are not for the image.

- **Email.** ONCE's email settings are Warder's `SMTP_*` settings below, so what you enter there [wins over Warder's own page](#email). Leave them empty to set the mail server in Warder instead. The mail server must take STARTTLS, or TLS on port 465. Add other settings with `--env`, such as `--env SMTP_SECURITY=tls`.
- **Updates.** ONCE updates the application every day, unless you turn that off, and when you change its settings. It starts the new version beside the old one, which then hands the data directory over to it: for about a second, until the new one answers `/up`, ONCE's proxy refuses requests. If the new version does not start, the old one takes the data directory back and goes on, and ONCE says that the update failed.
- **Backups.** ONCE pauses Warder while it copies the volume, so a backup has the data as a crash at that moment would have left it, which Warder starts on as after a crash. Requests wait meanwhile. When `once restore` puts a backup back, Warder checks it before it starts, as it checks its own backups, and starts with all Notifications muted, so that a copy alerts nobody: resume them in the Organisation's Settings once it is the one in use.
- **Commands** run in the container, such as `once exec errors.example.com warder recover owner@example.com`.

## The setup code

A new server asks for a setup code before it lets anyone create the Organisation, so that a stranger who finds the address first cannot take it. Only someone who may run commands on the server can see the code:

```sh
sudo warder setup-code
```

Warder makes up a new code each time it starts, so after a restart the one that the installer printed is no longer right. It does so until the Organisation exists, and keeps the code out of its log. To choose the code yourself, as for a server that a script sets up, give the installer `SETUP_CODE`, with at least 16 letters and digits. Once the Organisation exists there is no code any more, and you can remove the setting.

## The Installation key

The Installation key encrypts the secrets that you enter on Warder's pages, such as the password of your mail server, before they are stored. It is the setting `SECRET_KEY_BASE`, with at least 32 characters. Warder takes it only from the environment, and never writes it to its data directory or a backup, so that a stolen backup does not give those secrets away. Without a key Warder runs as well, and only what needs one is closed. With one that is too short it does not start.

- **With the installer** there is nothing to do. It makes a key for a new server and adds it to `/etc/warder/warder.env`. A server that has none gets one at its next update, or when you run the installer again: your own, if you give the installer `SECRET_KEY_BASE`. It never replaces a key, also not one that you set in a drop-in of `warder.service`. If a quote in `/etc/warder/warder.env` is never closed, it adds none and says so, as the key would become part of that value: close the quote first.
- **With ONCE** there is nothing to do either: ONCE gives each application a key of its own.
- **In any other container**, make one once, and give the container the same one each time it starts:

  ```sh
  openssl rand -hex 32
  ```

  Keep what it prints where you keep the container's other secrets, and pass it as `SECRET_KEY_BASE`.

**Keep a copy of the key, but not beside the backups:** whoever has both can read the secrets. On an installed server, `sudo grep SECRET_KEY_BASE /etc/warder/warder.env` shows it. If the key is lost or changed, Warder still starts, with all its data. Only the secrets that it encrypted cannot be read, until the right key is back or you enter them again. For now that is the password of the mail server: [email](#email) is off until then.

## Email

Warder sends Invitations, password resets and Notifications through a mail server that you choose. Without one it sends no email, and an Invitation shows its link to pass on instead. There are two ways to set it, and one is enough:

- **On Warder's pages:** open Settings in the Organisation's area as an Owner, enter the mail server under Email, and save. It applies at once, without a restart, and emails that wait go through it too. This needs an [Installation key](#the-installation-key), which encrypts the password before it is stored; the installer and ONCE give one. The password is never shown again, and is asked for again when the host, the port, the security or the user name changes. "Turn off email" deletes the mail server and its password, and drops the emails that wait in memory.
- **In the server's environment,** with the `SMTP_*` settings and `MAILER_FROM_ADDRESS` [below](#settings), as for a server that a script sets up. A change needs a restart.

**The environment wins, as a whole.** If any of those settings is there, all are taken from there, and Settings only shows them, without the password. What was saved on the page is kept but not used. Warder does not start while one that is needed is missing or wrong there, and says which. An empty one counts as not set.

**To try it,** press "Send a test email" under Email in Settings, whichever way the mail server is set. The email goes to you, at the address that you sign in with. If it fails, the page says at which step, such as the sign-in, and with which codes the mail server answered, such as `535 5.7.8`. It leaves out what else the mail server said, as that can repeat the password. A mail server that has not taken the email after 10 seconds counts as failed.

While email is off, Settings and the page with the Invitations say so and link to the form.

The mail server may be on your own network: it does not have to be listed as those of Channels are. Warder sends a password only over an encrypted connection, so a mail server without encryption has to take email without one.

**To move from the environment to the page:**

1. Remove all the `SMTP_*` settings and `MAILER_FROM_ADDRESS` from the environment. On an installed server they are in `/etc/warder/warder.env`.
2. Restart Warder: `sudo systemctl restart warder`. Email is off from now on.
3. Enter the same values in Settings, save, and send a test email.

**If the Installation key is lost or changed,** such as on a new server after a restore, the saved password cannot be read. Warder runs, but email is off, and Settings and Self-health say so and what to do. Put the right key back and restart Warder, or enter the password again. Without any key, set one first, as the form needs it.

## Updates

Every day, at a random time in the first hours after midnight, Warder looks for a new release in the same place as the installer did, and checks it against its `SHA256SUMS`. If there is one:

1. it takes a backup into `/var/lib/warder/backups`, while the server goes on;
2. it installs the release with its own installer, which adds an [Installation key](#the-installation-key) to the settings if there is none, restarts the service and waits until it listens;
3. it watches the new version for two minutes: if it stops, or processing is stuck at the end, as `/up` and `sudo warder status` say, the update has failed.

If the new version does not start or is not well, the version before comes back, with its data as in the backup and all that the server took after it: what SDKs sent and Warder answered is never lost, also what the new version took meanwhile. What people changed on the pages while it ran is not kept. An Installation key that the update added stays in the settings, where an older version ignores it. Notifications are not muted then, as it is the same server, but a Notification sent while the new version ran may be sent again. A release that failed is not tried again by the daily update. If the update is cut off, as by a loss of power, it goes back in the same way before the service starts again.

The service is stopped only for its restart. `journalctl -u warder-update` shows what each update did, and `systemctl status warder-update` whether the last one failed.

To update now, also to a release that failed before:

```sh
sudo warder update
```

To stop the daily updates, and to start them again:

```sh
sudo systemctl disable --now warder-update.timer
sudo systemctl enable --now warder-update.timer
```

Running the installer again leaves them as you set them.

## Settings

Each is an environment variable. On an installed server they are in `/etc/warder/warder.env`. `warder --help` lists them too, as flags, except those for email, the setup code and the Installation key.

| Setting | What it does |
| --- | --- |
| `DATA_DIR` | The directory that holds everything Warder stores, which is all that you need to protect. The installer sets it to `/var/lib/warder`. |
| `BASE_URL` | The address people open, such as `https://errors.example.com`, or `https://example.com/warder` with a path. Forms sent from any other address are refused. If it begins with `https` and `LISTEN_ADDR` is not set, Warder serves TLS itself. |
| `LISTEN_ADDR` | Where to take plain HTTP, such as `127.0.0.1:3000` behind a proxy. Without it, that is `127.0.0.1:3000`, unless Warder serves TLS itself. |
| `TRUSTED_PROXIES` | The proxies in front whose `X-Forwarded-For` says whom a request is from, as addresses or networks with spaces in between, such as `127.0.0.1` or `10.0.0.0/8`. None by default, so that the client is the address that connected. See [Behind a proxy](#behind-a-proxy). |
| `TLS_LISTEN_ADDR` | Where to take TLS when Warder serves it itself. Default `[::]:443`. |
| `REDIRECT_LISTEN_ADDR` | Where to take plain HTTP then, which is sent on to `https`. Port 80 of the server must lead here, as the certificate authority asks there. Default `[::]:80`. |
| `ACME_DIRECTORY` | The certificate authority, whose terms you agree to. Default Let's Encrypt, `https://acme-v02.api.letsencrypt.org/directory`. Warder renews its certificate when the authority advises, or after two thirds of its lifetime. |
| `CHANNEL_HOSTS` | What Channels may reach besides public addresses over TLS, with spaces in between: a host and port, and after a `=` its private addresses, such as `chat.internal:443=10.0.0.5`. Add `unencrypted` to allow plain connections: `chat.internal:80=10.0.0.5,unencrypted`. |
| `ONLY_CHANNEL_HOSTS` | `true` lets Channels reach nothing but `CHANNEL_HOSTS`. Default `false`. |
| `DAILY_BACKUPS` | Whether to take a backup every day into `backups` in the data directory, and keep those of 30 days. Default `true`. |
| `BACKUP_SPEED` | How many MB a second a backup may write at most, so that it leaves the disk to what SDKs send. `0` is no limit. Default `32`. |
| `SMTP_ADDRESS` | The mail server for email: Invitations, password resets and Notifications. Without any of the settings for email here, an Operator can set it in Settings; see [Email](#email). |
| `SMTP_PORT` | Its port. Default `587`. |
| `SMTP_SECURITY` | `starttls`, `tls`, or `none` for a mail server nearby without encryption. Default `tls` on port 465, else `starttls`. |
| `SMTP_USERNAME` | Who to sign in to the mail server as, if it asks. |
| `SMTP_PASSWORD` | The password for that. These settings are only taken from the environment, never as flags, which others on the server could see. |
| `MAILER_FROM_ADDRESS` | The address that email comes from, such as `warder@example.com`. |
| `SETUP_CODE` | The [setup code](#the-setup-code), with at least 16 letters and digits. Without it, Warder makes one up at each start. Only taken from the environment, as those for email are. |
| `SECRET_KEY_BASE` | The [Installation key](#the-installation-key), with at least 32 characters. The installer and ONCE set it. Without it, the mail server cannot be set in Settings, and all else works. Only taken from the environment too. |

## Behind a proxy

To have your own proxy serve TLS, set `LISTEN_ADDR=127.0.0.1:3000` and `BASE_URL` to the address of the proxy, with a path if Warder is to be under one. Set `TRUSTED_PROXIES` to the address the proxy connects from, such as `127.0.0.1`, or to its network, such as `10.0.0.0/8`, with spaces between several. The proxy should pass requests to that address as they are, with the path, and:

- add the address it was called from at the end of `X-Forwarded-For`, as nginx's `$proxy_add_x_forwarded_for` and Caddy do. For a request from a trusted proxy, Warder takes the last address there that is not one of `TRUSTED_PROXIES`; from any other address, the header counts for nothing, so that nobody else on the same computer or network can name a client. Without `TRUSTED_PROXIES`, the client is always the address that connected. Behind a CDN in front of your proxy, that last address is the CDN's, unless your proxy first puts the address that the CDN names in its own header at the end of `X-Forwarded-For`;
- take bodies of up to 20 MB, which SDKs may send;
- not hold back what Warder sends, and keep a connection open for an hour, for the live Stream view of Logs;
- **never limit the rate of requests to Warder itself, or answer `429` on its behalf.** A `429` without Sentry's `X-Sentry-Rate-Limits` header makes every SDK stop sending everything for a while: every category, Check-ins too, so that Cron Monitors report missed runs. Warder answers its own `429`s with that header, naming only what it refuses.

With nginx, for example:

```nginx
location /warder/ {
    proxy_pass http://127.0.0.1:3000;
    proxy_set_header Host $host;
    proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
    proxy_http_version 1.1;
    proxy_buffering off;
    proxy_read_timeout 1h;
    client_max_body_size 20m;
}
```

**Browser applications** send from the pages of your users. Chromium blocks public pages served over plain `http` from sending to a server on a private address, such as one on your own network. Give Warder a public address if a browser application is to reach it.

## Backups and recovery

Warder takes a backup every day into `/var/lib/warder/backups` and keeps those of 30 days. A backup holds everything as it was at one moment, while Warder goes on taking data. To take one now, and to see where it is:

```sh
sudo warder backup
```

The `warder` command reaches the running service through the socket in its data directory, and runs as the user `warder`. Copy backups to another server or disk: those on the server are lost with it. A backup holds secrets, such as sessions, DSNs and the private key of the certificate, so keep the copies as safe as the server. It does not hold the [Installation key](#the-installation-key): keep a copy of that elsewhere, and set the same one on a new server that you restore a backup on. With another, enter the password of the mail server again, as [Email](#email) says.

To restore one, here or on a new server with Warder installed, put the backup where the user `warder` can read it, stop the service and restore it. Warder starts with all Notifications muted, so that a copy alerts nobody: resume them in the Organisation's Settings once it is the one in use.

```sh
sudo systemctl stop warder
sudo warder restore /var/lib/warder/backups/2026-01-31T03-00-00Z
sudo systemctl start warder
```

**If nobody can sign in**, because the only Owner lost their password, print a link through which they set a new one. It works once, within an hour:

```sh
sudo warder recover owner@example.com
```

`journalctl -u warder` shows what the service logged.
