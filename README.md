# Warder

Warder is source-available under the Functional Source License, Version 1.1, MIT Future License (`LICENSE.md`): you may run it for your own organisation, change it and share it, for any purpose except offering it as a competing commercial service. Each version becomes MIT two years after its release.

## Self-hosting

Warder is one program with one data directory. It takes Events, Logs and Check-ins from the Sentry SDKs that your applications use already: you only change their DSN. It fits a server with 1 CPU and 512 MB of memory.

One command installs it on a Linux server, amd64 or arm64, with systemd and a name in DNS that leads there. It serves TLS itself, updates itself and takes a backup every day:

```sh
curl -fsSL https://github.com/ezolu/warder/releases/latest/download/install.sh | BASE_URL=https://errors.example.com sh
```

It prints a setup code at the end. Open the address and enter the code there to create your Organisation.

With [ONCE](https://github.com/basecamp/once), use the image:

```sh
once deploy ghcr.io/ezolu/warder:latest --host errors.example.com
once exec errors.example.com warder setup-code
```

**[The self-hosting guide](docs/self-hosting/README.md)** has the rest: [settings](docs/self-hosting/README.md#settings), [running behind a proxy](docs/self-hosting/README.md#behind-a-proxy), [updates](docs/self-hosting/README.md#updates), and [backups and recovery](docs/self-hosting/README.md#backups-and-recovery). What changed in each version is in [`docs/releases/`](docs/releases/).

## Contributing

See `CONTRIBUTING.md`. Report security issues as `SECURITY.md` says, and read `TRADEMARKS.md` before you name a fork.
