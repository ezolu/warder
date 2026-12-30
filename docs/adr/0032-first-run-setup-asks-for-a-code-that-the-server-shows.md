# First-run setup asks for a code that the server shows

First-run setup made whoever opened the address first the Owner. A server is public from its first start, and its name is in the public logs of certificates moments later, so a stranger could come before the Operator.

Setup now asks for a **Setup code**. The server makes one up at each start, with 100 bits, and keeps it in memory. `warder setup-code` prints it through the socket in the data directory (ADR 0011), and the installer prints it at the end. An Operator can set one with `SETUP_CODE`, only in the environment, as others on the server can see arguments. Once the Organisation exists, nothing asks for a code and the command shows none.

A wrong code creates nothing, and is refused before a password is hashed. Guesses are not limited, as for Recovery codes: a limit would let a stranger who keeps guessing shut the Operator out. So a code that an Operator sets needs at least 16 letters and digits, and Warder does not start with a shorter one.

## Considered Options

- **Printing the code in the log.** Logs are often sent to other places and read by more people than may run commands on the server.
- **Storing the code in the database.** It would stay the same over a restart, but it needs a migration and would be in backups. The command always shows the one that counts.
- **Setup only from the server's own address.** Behind a proxy or in a container, every request can seem to come from there.
- **Creating the Owner with a command.** A password typed there, or passed as an argument, is easier to leak than one typed into the page.

## Consequences

- A script that sets up a server through the page has to set `SETUP_CODE`, or ask the command.
- An installation that was set up before is not changed. One that was installed and never set up asks for a code after its update.
- A binary that holds many Organisations has no first-run setup (ADR 0017), and so no code.
