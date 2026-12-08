# Warder

Warder is source-available under the Functional Source License (`LICENSE.md`, FSL-1.1-MIT) and made to be self-hosted by one organisation. This file is for anyone, person or agent, who changes this repo.

## Build and test

Warder needs the Rust version in `rust-toolchain.toml` (rustup installs it by itself), a C compiler for SQLite, and Linux or macOS. Releases are for Linux, and CI runs there.

```sh
cargo run -- --data-dir data      # run it, and open http://127.0.0.1:3000; Ctrl-C stops it
cargo build --release             # build target/release/warder
```

`cargo run -- --help` lists the settings and the commands. Each is a flag or an environment variable, and those for email are only the latter. Set `BASE_URL` to the address people open, such as `https://example.com/warder`; forms sent from any other address are refused. Behind a proxy that serves TLS, set `LISTEN_ADDR` too, such as `127.0.0.1:3000`. With an `https` address and no `LISTEN_ADDR`, Warder serves TLS itself on ports 80 and 443, and asks Let's Encrypt for a certificate. To try that out, set `ACME_DIRECTORY` to an authority for tests.

CI runs these on every pull request. Run them before you commit:

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
scripts/check-assets              # needs Python 3; contrast of the colours and size of the assets
scripts/check-licences            # needs Python 3; downloads a pinned cargo-deny the first time
```

After a change that could cost memory, CPU or writes to disk, also measure the budget of ADR 0016, as `docs/budget.md` says. It needs Docker and about 12 minutes, and CI does not run it.

After a change to what SDKs are answered, also run `cargo test --locked live::check -- --ignored`. It needs Docker, and CI runs it too.

After a change to TLS or certificates, also run `cargo test --locked certificates:: -- --ignored`. It needs Docker, and CI runs it too.

`cargo test server::` runs only the tests over HTTP, and `cargo test process::` those that start the binary. One of the latter watches an idle server for 17 seconds, and only on Linux can it see whether the process wakes. `cargo test crashes::` kills the binary at many moments. Run it a few times after a change to what is written, or in which order.

## How the code is laid out

- `src/lib.rs` is the core, a library. `src/main.rs` only calls it, so that another binary can be built on it (ADR 0002).
- `src/server.rs` starts and stops the whole server. The binary and the tests start it the same way.
- `src/commands/` holds what a person tells Warder to do on the server, such as `warder recover`. The running server does it, asked through the socket in the data directory; if none runs, the command does it itself (ADR 0011).
- `src/storage/` holds the databases. `Storage::write` runs on the one writer, in one transaction; `Storage::read` uses a read-only connection. What is also held in memory follows the database through `Storage::write_then`, which runs on the writer right after the commit, even if the caller has gone. Nothing else opens a database. The Backlog is a second database (ADR 0015): `Storage::accept` saves an envelope there together with all others that wait, `Storage::waiting` hands them out with the Organisations and then their Projects in turn, and `Storage::write_processed` stores what came of some and then removes them. The two do not commit together, so that work must be safe to repeat. If the Backlog's file is damaged, `repair.rs` starts a new one with what can still be read, and keeps the old one as `backlog.damaged`. Each Project has one more database for each UTC day of its Logs (ADR 0009): `Storage::write_logs` writes to one, and `Storage::read_logs` reads them without the writer. Use `Storage::read_logs_for` for a read that could take long: it gives the work a `TimeLimit`, which ends its queries when the time is up or the person leaves. There can be thousands, so the writer keeps only the last 16 open.
- `src/storage/migrations/` holds the schema, `backlog/` in it that of the Backlog, and `logs/` that of a day of Logs, which has no Organisation's id because the file belongs to one Project. To change it, add a file and name it in `migrations.rs`. Never change one that was released. Every table with an Organisation's data has `organisation_id INTEGER NOT NULL`, and a test checks it.
- `src/people/` holds the Organisation, Users, Members, Roles, passwords and sessions. `password_links.rs` makes the links through which a User sets a new password: they work once, for an hour, and end all the User's sessions. To make one for something new, add a `Purpose`, which decides what else the link does: only recovery from the server signs the User in and can make them an Owner. Build the link with `Links::set_password` and `Links::with_origin`.
- `src/mailer/` sends all email, through the mail server in the Operator's environment settings. Emails that are not Notifications go out one at a time, with 10 seconds for each (ADR 0024). They wait in memory, because they can hold links that let someone in, and one that fails is logged and not sent again. Nothing of a mail server's answer is logged but its codes, because servers repeat what they were sent.
- `src/projects/` holds the Projects and the public keys in their DSNs. The active keys and the Rate limits are also in memory, where ingest looks them up (ADR 0014).
- `src/ingest/` takes what SDKs send to any address below `/api/`, and answers `200` once what Warder stores of it is in the Backlog. A body is read piece by piece, and what is not stored is dropped as it is read. It must be all there within 30 seconds. Every answer is made in `answer.rs`, because ADR 0005 has rules for all of them; `answer` in `tests/suite/support/sdk.rs` checks them on each answer a test gets.
- `src/room.rs` shares a fixed amount of room among the Projects (ADR 0014). There are two: the memory for what is being received, in `Ingest`, and the Backlog, in `Storage`. Whatever is to be stored takes its room as a `Held` before it is read, and a `Held` gives it back when it is dropped, so pass it along with the data. Take all the memory that a request can need at once, for every item that may follow: requests that hold some and wait for more would wait for each other.
- `src/losses/` counts what did not reach a Project: what Warder refused, and what SDKs say in a `client_report` that they dropped. Both are counted in memory and saved together 10 seconds after the first (ADR 0014), so a crash can lose them, but a clean stop does not. What can be lost and why are the closed lists in `names.rs`. To refuse something for a new reason, add a line to `Reason` there, count it with `Ingest::count_refused`, and add a `Limit` to the `Outcome` if the SDK is to wait. The frame shows it on every page of the Project.
- `src/processing.rs` takes what waits in the Backlog and has it stored: Logs first, then Events. If a group of envelopes fails, it finds the one to blame. Only the Project of that one waits. A failure of the disk is tried again every 10 seconds for as long as it lasts. Any other, a panic too, counts as a try of the envelope, and after three, a second apart, it is set aside in the Backlog's file for 7 days. `Error::is_of_the_data` in `src/storage/mod.rs` tells the two apart, so a new kind of error needs its place there.
- `src/events/` groups Events into Issues and stores them, with each payload in a file (ADR 0007). It also reads them for the pages. The keys that `grouping.rs` makes are in people's databases, so a change to any of them needs a new version of Grouping. Read a payload with `parse_payload`, never with `serde_json` alone: SDKs send text that was cut in the middle of a character.
- Whatever the lists of Issues show is kept as Events arrive, in the transaction that adds the Event's row, so that one that is processed again is not counted again. `storing.rs` does it: the count, the times and the sparkline (`hours.rs`) are in the row of the Issue, which is written for each Event anyway. An Issue stays when its Events are deleted, and keeps all of this.
- `breakdown.rs` there counts the values of each Tag of an Issue in that transaction too, in `issue_tags`. Only 30 values of a key and 100 keys have rows, so a Tag with a new value on every Event cannot make it grow. A frequent value still gets a row, however late it first comes, and the file says how. The counts are of all Events that an Issue ever had, so leave them when Events are deleted, and delete them with the Issue.
- The search for Issues is in `src/events/` too. `search.rs` reads what people type; it is not the language of the Logs. `index.rs` puts the words and the Tags of an Event into one FTS5 index, `event_index`, because everything in a search has to be true of the same Event. To delete an Event, also delete its row there: its `rowid` is the id of the Issue times 2^32, plus `events.number`. An Issue has one more, with number 0, for its title. `event_names` has the Environments that the filters offer, and `releases` the Releases.
- `list.rs` there finds the Issues of a page. A page goes on from a `Position`, in which each Issue has the place that it had when the first page was opened, so new Events cause no gaps and no repeats. It needs `events.id` to only go up. A search goes two ways in turn, and whichever is first has the page. For a new filter that is true of an Issue, such as its state, see to it that both ways (`Down` and `List::places`) ask for it. The state is in the index that both lists read, so a change of state only has to set `issues.state`.
- `lifecycle.rs` there decides what becomes of an Issue, and writes its history. Whatever changes an Issue, a person or something that arrives, has to go through `change`, which sets the state, raises the `revision` and adds to `issue_history` in one transaction. For something new that a person can do, add an `Action`, and for something new that can happen, a `Happening`. An action comes with the revision that the person saw, and is refused if there is a newer one. One that would change nothing is skipped: `Status::is_changed_by` says which, and the pages do not offer those. The ids in `issue_history` are in the order in which the entries were committed, so whoever has to act on them can go on after the last one they read.
- `mutes.rs` there has what a Mute needs beyond that. `change` removes the Mute of an Issue that gets another state, so nothing has to end one by itself, and the history says why each one ended: `Happening::MuteEnded` with an `End`. Whoever acts on ended Mutes reads them there. Events count for a Mute until a volume in the transaction that stores them, by when they arrived, and the times are in `mute_arrivals`, so leave those when Events are deleted. Delete them and the row in `mutes` with the Issue.
- An Event that was in the Backlog before the Mute does not count. That is told by the id of its envelope, for which `Storage::write_among_arrivals` gives the last one. So these ids only go up, also if the Backlog's file is replaced: a new one starts with the time in milliseconds.
- One task, `EndingMutes`, ends the Mutes whose time has come. It sleeps until the first of them, which `Issues` holds in memory, as `next_end`. Whatever else starts or ends a Mute until a time has to set that after the commit, as `Issues::act` does.
- The history names a Member by their id and by the name that they had when they acted. While they are a Member, pages show the name that they have now, and later the stored one, marked as a former Member. So removing a Member needs no change to it. It stays when Events are deleted, and so do the `releases`.
- `releases.rs` there has the one order of Releases (ADR 0006). It is in the columns `epoch`, `precedence` and `id`, and an index has it, so compare Releases in SQL with all three and never by their names. An Issue that awaits the next Release needs no note of which was the highest: whichever new one is higher than all others resolves every Issue of its Project that waits.
- `src/pages/issues/list.rs` draws both lists. All that is asked is in `Asked`, and so in the address: without a `state`, a list has the open Issues, and `state=all` has all. The Issue that was chosen is there as well, as `preview`, and `preview.rs` draws it beside the list. `acting.rs` draws what a person can do with an Issue, there and on its page, and leads back to the same place with what the form says about it. On a small screen the CSS shows it instead of the list. `assets/preview.js` only puts it there without loading the page again, so that the list does not move. A link to another list or page of it leaves the preview out.
- Events and Logs of the same trace lead to each other, across all Projects of the Organisation. `around.rs` in `src/logs/` finds the Logs beside an Event, and `in_trace.rs` in `src/events/` the Issues for the page of a Log. Read the id of a trace with `events::trace_id`: the zeros that some SDKs send are no trace. Logs can take a second to read, so the page of an Event is sent without them first, and `frames::signed_in_with_last` adds them at its end. That works without a script. Whatever else goes onto that page has to stand before them in the HTML; the CSS puts them beside the Event.
- `src/pages/issues/carried.rs` makes what an Event carried ready for its page. SDKs differ in the shapes they send and anyone with a DSN can send anything, so it takes every shape: what it does not know is shown as it is or left out. Each part of the page has a `Room`, which limits how much of a payload is shown, and the page says what was left out. Take the room for whatever you add. The payload itself has an address of its own, as JSON, and is never written into the page.
- `src/logs/` stores Logs and reads them for the pages (ADR 0020). A row's id is its time, so read them by id and never sort. A batch is known by its hash, so it is stored once however often it comes. Messages and Attributes are compressed with the dictionary in their file. A new file gets one made from the Project's last day or, if that had few Logs, a copy of its dictionary. `first.dictionary` is for a Project without any; `dictionary/first.rs` makes it and says how.
- The search for Logs is in `src/logs/` too. `search.rs` reads what people type into a `Search`, which can be stored and has a version: what was stored must find the same later. `candidates.rs` searches one file: an index gives candidates, the newest first, and each is checked against the whole search. `reading.rs` goes back through the files of all Projects, one slice of time after the other, for one second (ADR 0021). SQLite's index of words cannot be interrupted between two matches, so never search it over more than a slice.
- A saved search is stored in that form, by `saved.rs`, with the time and the view of the page. `search/written.rs` writes it as text again, and its link is an ordinary address with that text, so nothing else has to know that it was saved. If you change the language, change what is written with it: `Logs::save` refuses a search that would not be read as the same. For something new in the address of the Logs, decide in `Asked::kept` whether it is saved.
- The counts beside the Logs are there as well (ADR 0021). `hourly.rs` keeps those of each hour in the main database, and reads them if a search is only for severities. `tally.rs` counts the newest 10,000 matches for any other search, and for Attributes always. A file of Logs and the main database do not commit together, so each batch has a number in its file, and `counted_logs` says up to which one they are counted. That works because the batches of a Project are always processed in order, also when they come again. To delete a day of Logs, delete its file first and then its rows in `log_counts`, `log_names` and `counted_logs`: without the last, a batch that is still in the file would be counted again if an SDK sent it again.
- The Patterns view counts the Log patterns of everything that a search finds. `patterns.rs` takes whole hours from `hourly.rs` if it can. Otherwise `slices.rs` reads each Log, one slice of time after the other, and drops the slice in which the time is up, so that a count is exact for the time it covers. One such count runs at a time (ADR 0021): take the turn with `Logs::turn_to_count`, which gives up after 10 seconds, and only then make the `Period`. The turn goes with the work to its thread, so the next count starts when the last has really ended, also if the person left.
- The Stream view shows Logs as they arrive, over a connection that stays open. `live.rs` in `src/logs/` hands the positions of Logs that were just stored to those who watch, and does nothing if nobody does. `src/pages/logs/live.rs` reads those Logs, checks them against the search and sends them, at most every half second. While the browser takes one piece, nothing more is read and at most 5,000 positions wait, so a slow one costs little and gets the newest. The view says when Logs were left out. Each connection starts with the newest Logs, so the script only has to open another one after a pause.
- An answer that goes on after the check of a request must end with the session or the Role: wait for `Staying::ended` in `src/pages/access.rs`, and ask `Staying::is_allowed` before sending data. Both rely on `People::write`, so use that, and not `Storage::write`, for whatever can end a session, or change a Member or a Role. It must also end when the server stops, as `Live::close` does, or the stop waits 5 seconds for it.
- `src/tls/` serves TLS without a proxy (ADR 0003). One task, in `renewal.rs`, gets the certificate and sleeps until the next thing is due: to renew it, or to ask the authority again when it wants that, as RFC 9773 requires. The certificate and the account with the authority are in the main database, with their private keys. Nothing there uses the waiting or the HTTP client of `instant-acme`, which would go around the `Clock`.
- `src/pages/` holds the pages, with their templates in `templates/` and their files in `assets/`. All of it is compiled in, and there is no front-end build.
- `src/clock.rs` is the only place that reads the time or sleeps. Pass the `Clock` in, and wait with `Clock::sleep_until`. Clippy refuses the usual ways around it; in SQL, never use `CURRENT_TIMESTAMP` or `'now'`.
- Nothing polls (ADR 0016). Work waits for a message or for a time when something is due.

## Adding a page

1. Write a handler that returns `Result<Response, Failure>`, and a template of the page's middle only. `frames::signed_in` or `frames::split` puts the frame around it.
2. Add its address in `src/pages/mod.rs` with `Routes::get` or `Routes::post` (or `Routes::any`, for a handler that answers every method itself), which need an `Access`: who may open it. There is no other way to add one; clippy refuses axum's own. The check runs at each request, before the handler. Ask for a `Member` to know who it is. On a page of one Project, name it `{project}` in the address and ask for an `OpenProject`, which is only ever one of the Member's Organisation. An address for programs, such as SDKs, is an `Access::OutsideCall`: it gets no session and needs no form token, so its handler must check itself who is calling.
3. Build every link with `links.in_organisation(...)` if it shows or changes an Organisation's data, and with `links.of_installation(...)` if not, in templates too. `redirect` takes nothing else.
4. Put `{{ visit.form_token() }}` in every form, and send it with `post`. A form without it is refused. Draw its fields with `Field`.
5. Make it work without JavaScript. The content security policy allows no script and no inline style. Only the Stream view of Logs has a script, `assets/live.js`, and the lists of Issues, `assets/preview.js`; `allow_script` opens the policy for those pages alone. What needs a script is `hidden` until it runs.
6. Use the classes and colours of `assets/app.css`. A new colour goes at its top with a light and a dark value, and into the pairs of `scripts/check-assets`. A new icon is a symbol in `assets/icons.svg`, from the same version of Lucide.
7. Add it to `all_pages` in `tests/suite/signing_in.rs`, which checks the links, forms, ids and icons of every page.

## Adding a command

1. Add it to `Command` in `src/commands/mod.rs`, with its arguments. The comments there are its `--help`. The same type goes through the socket, so there is nothing to add for that.
2. Do it in `Command::run`, and return what to print. What it needs of the server goes into `Context`, which is made in `src/server.rs` for the running server and in `run_here` for when none runs. A reason not to do it is an `Error`, in words for the person who typed the command.
3. Log what it did where it is done, without secrets. Only the server keeps a log: a command that does the work itself prints, and logs nothing.
4. Test it with `command` in `tests/suite/support/process.rs`, which runs the built binary. It also reaches a `TestServer`, whose clock the test can move. `tests/suite/recovery.rs` shows how, with and without a server.

## Sending an email

1. Without a mail server, `App::mailer` is `None`. Then do not offer what needs email, and say what to do instead.
2. Give `Mailer::send` a future that returns the `Email`. It returns at once, and the future runs when it is the email's turn. Do there whatever must not show in how long the page takes, such as whether a User exists. `write_reset` in `src/pages/password.rs` shows how.
3. Build the links with `Links`, as on a page, and then `Links::with_origin`. The text is plain, with each link on a line of its own.
4. Test it with `MailServer` in `tests/suite/support/mail.rs` and `TestServer::start_with_mail`. `next()` waits for an email, `hang` and `reply` make the server fail at a step, and `start_with` gives one with TLS, for which Warder has to be a process. `tests/suite/resetting.rs` shows how. No test sends to any other mail server.

## Tests

Test what an SDK, a browser or a person would see, not tables or private functions.

- `tests/suite/server.rs`: nearly every test. `TestServer::start()` runs the real server in the test's process, over real HTTP, on a temporary data directory. Time stands still until the test calls `server.clock.advance(...)`. Work that this wakes has not finished when `advance` returns, so wait for what it changes. `server.clock.next_deadline()` waits until the server sleeps, and says until when.
- `Browser` in `tests/suite/support/browser.rs` is a browser without JavaScript: it opens pages, keeps cookies and sends forms by the name of their button. `tests/suite/signing_in.rs` shows how, and `set_up` in `tests/suite/support/people.rs` starts with an Owner signed in.
- `Sdk` in `tests/suite/support/sdk.rs` sends Events with the DSN from a Project's settings. They are grouped after the answer, so open the page with `open_until_it_shows`. Those of one Project are processed in order: once a later one shows, the earlier ones were processed too.
- `tests/suite/events.rs` tests the page of an Event. `Page::section` gives the text below a heading. If the page shows something new, add it to `filled_with`, which checks that it is escaped, and to the parts in `an_event_of_any_shape_opens`.
- `tests/suite/finding.rs` tests the lists of Issues, their pages and the search. `Page::issues` reads a list. After a change to how they are found, also run `cargo test --locked --release --lib lists_stay_quick -- --ignored --nocapture`, which prints how long they take with 50,000 Issues. It needs two minutes and about half a gigabyte of space.
- `tests/suite/traces.rs` tests how Events and Logs of the same trace lead to each other. `open_at_once` there gets what a page shows before its Logs are read. To let a second pass only once a file of Logs is being read, wait with `until_it_is_read`.
- `tests/suite/resolving.rs` tests what becomes of an Issue, Regressions, the order of Releases and the history. `Shop` in `tests/suite/support/shop.rs` sends Events from a Release, and presses a button once they are processed.
- `tests/suite/muting.rs` tests Mutes and how they end. `until_it_waits_for` there says exactly which times the server sleeps until, so that no timer is left over.
- `tests/suite/triaging.rs` tests the preview beside those lists, and the breakdown of Tags, which `Page::counts` reads. No test runs the script of the preview, so after a change to it, try it in a browser with a long list: choose Issues further down, go back and forward, close the preview, resolve an Issue that was resolved in another tab, and sign out in another tab. The list must not move.
- `tests/suite/searching.rs` tests the search for Logs. Time stands still in a test, so a search has no limit until the test moves the clock. `make_endless` there gives it a file that it cannot get through, and `open_until_time_is_up` lets its second pass.
- `tests/suite/saving.rs` tests saved searches. That each kind of condition finds the same once it was saved is tested in `searching.rs`, together with typing it, so add new ones to the list there.
- `tests/suite/counting.rs` tests the counts beside them, which `Page::counts` reads. Logs are listed a moment before they are counted, so wait with `until_processed`.
- `tests/suite/streaming.rs` tests the Stream view. `Browser::watch` opens the connection of a page as the script does, and `Live::next` waits for a message. New Logs after the first wait until the test moves the clock by half a second. No test runs the script itself, so after a change to it, try it in a browser: pause, continue, many Logs at once, and signing out in another tab.
- `Sdk::log` sends Logs, which `log` makes for a time in seconds after the server's start. `Page::logs` reads a list of them, and `tests/suite/support/generated.rs` makes many that look real.
- `tests/sdks/` holds one folder for each Sentry SDK, with a small application and the `captures` of what its SDK sent with its own transport. `tests/suite/captures.rs` sends them to Warder again, without Docker or the network. `tests/suite/live.rs` runs the applications in Docker: `live::check` sees whether the SDKs do what Warder answers, and whether the snippets in a Project's settings work.
- `tests/suite/certificates.rs` tests TLS. `Authority` in `tests/suite/support/authority.rs` is a certificate authority in Docker, with keys made for each test, and stands for the way to Warder's host. `TestServer::start_with_tls` uses it with a clock that the test moves. No test asks a real authority.
- `tests/suite/process.rs`: only what cannot be seen from inside one process. `WarderProcess::start(...)` runs the built binary, `stop()` ends it with SIGTERM and `kill()` with SIGKILL.
- `tests/suite/crashes.rs` kills it again and again while SDKs send to it, at set times and right after a file has changed. Then it counts what was answered. If Warder writes something new, send it there too, and add its file to `moments`.
- `TestServer::break_disk` makes storing Events fail as a disk would, which keeps them in the Backlog until `mend_disk`. `tests/suite/setting_aside.rs` also shows how to make one envelope fail.
- `tests/suite/budget.rs` runs the release build in a container with hard limits, under load. `application_event` in `tests/suite/support/generated/events.rs` makes its Events. To load Warder with something new, add it to `Load`.
- A request without room waits for a second of the test's clock, so it waits until the test moves that. `tests/suite/room.rs` shows how, and `Sdk::stall` holds room.
- Wrap a wait that could last forever in `soon(...)`, so that the test fails and does not hang.

## Adding an SDK to the tests

1. Add a folder to `tests/sdks/`. No test needs a change: they go through the folders. `python-3` is the shortest to start from.
2. `sdk.json` says what the SDK calls itself, its version, the title of the Issue that its Event becomes, whether it can send Logs and Check-ins, and the language of its snippet (leave `snippet` out if the application cannot run that). `largest_batch` is only for an SDK that puts more than 100 Logs into one batch.
3. `Dockerfile` builds the application, with exact versions of everything. It is built from `tests/sdks/`, so folders can share files.
4. The application starts the SDK with the DSN in `DSN`, the Release `shop@1.4.2` and the Environment `staging`. If `MODE` is `everything`, it also turns on all that the SDK can send. If it is `snippet`, it runs the code in `SNIPPET` instead. Then it prints `ready`.
5. For each line on standard input it calls the SDK's own functions, waits until everything was sent, and prints `done`. The lines are `event`, `logs`, `check_ins` and `stopped`, and `many_logs` with a `largest_batch`; `Step` in `tests/suite/support/captures.rs` says what each sends. Never build an envelope by hand if the SDK can. It ends with its input.
6. Record it with `SDK=<folder> cargo test --locked live::record -- --ignored`, and check it with `live::check` in the same way. Without `SDK`, they go through every SDK.
7. Captures are public. Recording fails if it finds this computer's names, or an email or IP address that is not an example, but read what was recorded too: SDKs describe the processor, the memory and the kernel. Give the SDK made-up ones, as `node/machine.mjs` and the other files called `machine` do; never edit a capture.

## Rules for every change

- Never commit secrets or the files that usually hold them: `.env` (except `.env.example`), `*.pem`, `*.key`, `master.key`. CI scans every push with gitleaks.
- Never commit customer data or screenshots of real accounts.
- Sign off every commit (`git commit -s`) and keep the contributor grant in each pull request (`CONTRIBUTING.md`).
- A security issue is reported privately (`SECURITY.md`), never in an issue or pull request.
- Use the terms of `GLOSSARY.md`. A decision that is hard to reverse is written as an ADR in `docs/adr/`.
- No `CLAUDE.local.md`, and no `.claude/settings.json` that enables plugins: each contributor chooses their own agent's skills.

## Agent skills

### Issue tracker

Issues live in the GitHub issues of `ezolu/warder`. See `docs/agents/issue-tracker.md`.

### Triage labels

The five default triage roles, each label string the same as its name. See `docs/agents/triage-labels.md`.

### Domain docs

Single-context: one `GLOSSARY.md` and `docs/adr/` at the root. See `docs/agents/domain.md`.
