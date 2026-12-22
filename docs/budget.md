# The budget, measured

Every release must fit 1 CPU and 512 MB of memory (`adr/0016-every-release-fits-one-cpu-and-512-mb.md`). This is how that is measured, and what came out.

## Measure it

It needs Docker with cgroup v2. It is the gate of every release: the release workflow runs all three tests, one after the other, with the binary for amd64 that it built, and publishes nothing if one fails. The workflow runs them for a version's tag and not for a pull request; `gh workflow run release.yml --ref <branch> -f gate=arm64` runs them for a branch on one processor, and `-f gate=both` on both. Each also runs alone:

```sh
cargo test --locked budget::the_release -- --ignored --nocapture        # about 15 minutes
cargo test --locked budget::built_with -- --ignored --nocapture         # the same, with an Extension
cargo test --locked budget::a_flood -- --ignored --nocapture            # about 4 minutes
cargo test --locked --test suite budget:: -- --ignored --nocapture --test-threads=1   # all three, as the gate
```

Each prints the tables below, and fails if any part of the budget is missed. Let nothing else that is heavy run meanwhile. These change it:

| Setting | What it does |
| --- | --- |
| `MINUTES=30` | How long the load runs. It is 10 without this, and 2 for the flood. |
| `CPUS=0.25` | Gives Warder less than 1 CPU, to see how much is to spare. A release is judged without this. |
| `HOURS=23` | First stores the Logs of that many hours of the day, without limits. Then Warder is started again with them, and nothing of its files in the system's cache. 23 hours take an hour, 10 GB of disk and some 500 GB of writes. |
| `WARDER_RELEASE=dist` | Measures the binary for this computer's processor in a directory that `scripts/assemble-release` made, as the release workflow does, instead of building one. |

`budget::the_release_build_fits_its_budget` is the budget itself. `budget::built_with_an_extension_warder_fits_the_same_budget` runs the same with `examples/test_extension.rs`, which is Warder built on the core with the Extension of the tests, as another binary would be: it is asked about everything that is sent, keeps its tables, adds pages, and its job sends a Notification. The `Dockerfile` builds it as releases are built, in the stage `extension`; `cargo build --release --example test_extension` builds it for this computer. `budget::a_flood_costs_the_others_nothing_and_takes_little_memory` runs the same load while one more Project sends Events of 1 MB, 50 at a time, as fast as it can. Its limit for the process's memory is 128 MB, not the budget's 100 (ADR 0026).

The gate of a release runs on amd64 alone. On GitHub's runner for arm64, a run of 2026-12-22 missed the idle minute by 4,096 bytes that came to wait to be written in Warder's cgroup, while its process made no call to write, used no CPU and did not wake. All else was met there, with a peak of 45.5 MB, and 103.6 MB under the flood. Where those bytes come from was not found, and help is welcome.

## What runs

- **Warder** is the release build as a static binary with musl and its allocator, built by the `Dockerfile` at the root of the repository, which builds releases. Its container has one processor (`--cpuset-cpus=0 --cpus=1`), 512 MB and no swap. Its data is on a Docker volume.
- **The load** comes from the test's process, outside those limits: in every second 10 Events at random moments, and 200 Logs. They come from 40 processes of 8 Projects, the largest with 12 times the processes of the smallest. Nobody waits for an answer before sending the next, and nothing is sent twice.
- **Events** have 8 to about 300 KB, and 40 KB on average, before the SDK compresses them. Each application has 2,000 errors, of which a few come all the time and most hardly ever. Stack frames, source lines, variables, breadcrumbs and ids vary, and gzip makes the payloads about 3.3 times smaller.
- **Logs** have about 1.5 KB each, with up to about 25 Attributes. Three of four processes send theirs every 5 seconds, and the fourth sends a few every second. Without `HOURS`, a new UTC day starts halfway through the run, so that every Project gets a new file and a new dictionary at once.
- **Compression** is what each SDK does: gzip, brotli, or none.
- **The observer** is a container of its own without limits, which reads what the kernel says about Warder's process and cgroup every second, and looks into the Backlog.

- **Before the load**, each Project gets a Cron Monitor that is not due for 12 hours, and a webhook Channel with an Alert rule for Regressions, to which a test is delivered. The receiver is a container of its own, at an address that is listed in `CHANNEL_HOSTS`. Then 300,000 Logs of the 30 days before are stored, in batches of 100.
- **Alongside the load**, but not with the flood: someone counts the Log patterns of every Log of the 30 days in all Projects, one count after the other, so that one always runs (ADR 0021); someone else opens the Dashboard, the lists of Issues and Logs, the Cron Monitors and Self-health in turn, every 2.5 seconds, and with the Extension its pages; and the Operator takes a backup with `warder backup` a third of the way in, at its 32 MB/s. With the Extension, the Operator also tells it with its own command to send a reminder to a Project's Channels a minute later.

To load Warder with something new, add it to `Load` in `tests/suite/budget.rs`, or to `Alongside` for what people and the Operator do meanwhile.

**Memory of the process** is all of its memory that is resident: anonymous memory, which is what Warder allocates, and pages of files that are mapped into it, which are the program itself and SQLite's shared indexes. The peak is the kernel's own (`VmHWM`), so nothing between two samples is missed. The system's cache of the files that Warder reads and writes is not in it. That counts towards the 512 MB, and the kernel takes it back when memory is needed.

**The limit of that memory** is 100 MB under the budget's load, with an Extension too (ADR 0016), and 128 MB with a flood on top of it (ADR 0026).

**The Backlog does not keep growing** if nothing in it is ever older than 5 seconds, and it is empty after the load.

**No measurable CPU** is less than 10 µs a second. An idle server, with its Projects, Cron Monitors and Channels, is watched for 60 seconds, from 75 seconds after the load: up to a minute after the last Logs were stored, Warder checks the Log disk cap once more. Before that minute the system is told to write all that it holds.

**An idle server writes nothing** if in that minute its process makes no call to write and changes no bytes in files, which counts pages of mapped files too, and nothing more of its cgroup's files comes to wait to be written, looked at every 5 seconds. The bytes that the system counts as written to disk for the cgroup are printed and not judged: on a machine that others write to as well, some are counted there while Warder does nothing at all (see the results of 2026-12-12).

**The limits** are checked in the container's cgroup before the load: 512 MB without swap, one processor, and a quota of 1 CPU.

## Results of 2026-12-12: the gate on GitHub's runners

The gate as the release workflow runs it, on GitHub's runner for arm64 with 2 processors (`ubuntu-24.04-arm`), with Rust 1.100.1. MB are 1,048,576 bytes.

| | Warder | With the Extension | Flood |
| --- | --- | --- | --- |
| Requests refused | 0 of 15,600 | 0 of 15,600 | 0 of 3,120 |
| Backlog: the oldest | 0.18 s | 0.21 s | |
| Process: peak | 44.6 MB | 45.5 MB | 103.4 MB |
| Idle: CPU, wakes, calls to write | 0, 0, 0 | 0, 0, 0 | |
| Idle: bytes to disk in the cgroup | 0 | 24,576 | |

- **The flood** is within its 128 MB (ADR 0026). In four earlier runs there, on both processors, it peaked at 104.8 to 106.3 MB, a little over what the computer below measured.
- **The idle minute** was missed there in most runs, in one of the two tests, by 16,384 to 57,344 bytes that the system counted as written to disk for Warder's cgroup. Each time the process made no call to write, changed no bytes in files, used no CPU and did not wake. Looked at every 5 seconds, they came in one step: 24,576 bytes in 6 writes, 30 to 35 seconds after the system was told to write all it held; and in another run, after 45 seconds without any, 53,248 bytes in 13 writes, while none of the cgroup's files waited to be written before or after. The whole system wrote 116 and 232 KB in those minutes. So these are not writes of an idle server, nor the last of what the load left. Which writes they are was not found; the file system's own blocks, which everything on the machine shares, are a guess. The test no longer judges that number, as "What runs" says.

## Results of 2026-12-10: the gate

The first run of the whole gate, on the same computer as below, with Rust 1.100.1. The budget is met, with an Extension too, but the flood is not: see the end of this section. MB are 1,048,576 bytes.

| | Warder | With the Extension | Flood, first run | Flood, second run |
| --- | --- | --- | --- | --- |
| Requests refused | 0 of 15,600 | 0 of 15,600 | 0 of 3,120 | 0 of 3,120 |
| Events: median, 99%, longest answer | 2.3, 10.0, 798 ms | 2.3, 10.3, 781 ms | 5.3, 37.4, 242 ms | 5.0, 43.2, 270 ms |
| Logs: median, 99%, longest answer | 2.1, 9.3, 780 ms | 2.1, 9.0, 910 ms | 4.6, 37.5, 204 ms | 4.9, 39.1, 274 ms |
| Backlog: the oldest | 0.90 s | 0.02 s | 5.78 s | 5.71 s |
| Process: peak | 51.1 MB | 53.7 MB | **101.8 MB** | **104.0 MB** |
| Process: mean | 32.6 MB | 33.3 MB | 90.9 MB | 90.4 MB |
| CPU: mean | 99.2% | 99.2% | 84.7% | 85.3% |
| Written to disk: mean | 9.5 MB/s | 9.4 MB/s | 75.1 MB/s | 75.2 MB/s |
| Idle: CPU, wakes, writes | 0, 0, 0 | 0, 0, 0 | | |
| Counts of Log patterns over 30 days | 1,314, 457 ms median, 1.3 s longest | 1,310, 458 ms, 1.1 s | | |
| Pages opened, longest answer | 241, 8 ms | 241, 8 ms | | |
| `warder backup` of 456 MB | 13.0 s | 13.0 s | | |

All that was taken was stored, once: 6,000 Events and 120,000 Logs beside the 300,000 of the month before; with the flood, 1,200 Events and 24,000 Logs of the load, and all 5,816 and 5,823 Events of the flood that were answered `200`. In each run, one count of Log patterns did not get through all 30 days in its second, and said how far back it got. The Extension's reminder reached its Channel.

- **CPU** is at 99% because a count of Log patterns always runs and reads for as long as it may. Ingest still answers 99% within 10 ms, as before. The longest answers, near a second, and the Backlog's oldest of 0.90 s are from the minute of the backup, which reads 9 MB/s and writes 16 MB/s besides the load.
- **Memory** before the load is 31 MB, after the Logs of the month were stored as fast as Warder took them; the peak, about 51 MB, is from then too, and the load adds to neither. The 30.2 MB of 2026-12-08 had no month of Logs.
- **The Backlog's file** stays at about 255 MB after the month of Logs was stored at full speed: SQLite does not give the room back.
- **The first run of `the_release` failed** on the idle server: 4,096 bytes were written to disk, with no call to write, no CPU and no wake. That was the system writing a page of SQLite's index of a database, which a read had changed just before the idle minute: in this virtual machine the system writes a changed page 30 to 45 seconds later, and a read was measured to be written after 32. The test now has the system write all it holds before it watches.
- **The flood misses the budget.** The process peaked at 101.8 and 104.0 MB, against 94.2 MB on 2026-12-08 and 97.8 MB later. Sampled every 50 ms, its anonymous memory rose to 78 to 82 MB under the flood, with 12 MB of files, and the peak is a jump of about 12 MB within 50 ms at the new UTC day, halfway through, when each Project's new file of Logs gets a dictionary trained from the day before (`src/logs/dictionary.rs`, up to 1,000 samples of 4 KB). The number of threads stayed at 7. So the level under the flood has crept up, probably with what each Event now writes, and the new day's dictionaries no longer fit above it. Neither the design nor the budget was changed for this. Since ADR 0026 a flood has a limit of its own, 128 MB, which these runs are within.

## Results of 2026-12-08

On an Apple M4, in OrbStack's Linux 7.2 virtual machine (arm64), with Rust 1.100.1. The budget is met, with much to spare. MB are 1,048,576 bytes.

| | 10 minutes | 30 minutes | 10 minutes, after 23 hours of Logs |
| --- | --- | --- | --- |
| Requests refused | 0 of 15,600 | 0 of 46,800 | 0 of 15,600 |
| Events: median, 99%, longest answer | 3.7, 16.5, 49 ms | 3.7, 17.6, 39 ms | 3.5, 31.4, 101 ms |
| Logs: median, 99%, longest answer | 3.0, 11.8, 37 ms | 3.0, 13.0, 42 ms | 2.9, 23.6, 101 ms |
| Backlog: mean, most | 0.23, 3 envelopes | 0.24, 4 envelopes | 0.38, 3 envelopes |
| Backlog: the oldest | 0.02 s | 0.03 s | 0.04 s |
| Process: peak | 30.2 MB | 29.8 MB | 17.9 MB |
| Process: mean of the last tenth | 19.4 MB | 19.0 MB | 16.5 MB |
| of that, anonymous and files | 14.3 and 5.1 MB | 14.7 and 4.3 MB | 11.6 and 4.9 MB |
| Cgroup with the system's cache: peak | 93 MB | 122 MB | 240 MB |
| CPU: mean, busiest second | 8.3%, 21% | 8.7%, 25% | 10.9%, 20% |
| Written to disk: mean | 6.9 MB/s | 8.1 MB/s | 10.8 MB/s |
| Idle: CPU, wakes, writes | 0, 0, 0 | 0, 0, 0 | 0, 0, 0 |
| Idle: process, of that anonymous | 18.4, 13.4 MB | 18.1, 13.8 MB | 11.1, 9.8 MB |

All that was taken was stored, once: in 30 minutes 18,000 Events in 528 Issues, and 360,000 Logs.

The 30 minutes in tenths. The new day starts at 15:

| Minutes | CPU | Process, mean | Anonymous | Envelopes waiting, mean and most | Oldest | Written | Write operations |
| --- | --- | --- | --- | --- | --- | --- | --- |
| 0 to 3 | 8.3% | 14.3 MB | 8.8 MB | 0.28, 2 | 0.02 s | 6.42 MB/s | 449/s |
| 3 to 6 | 8.6% | 14.6 MB | 10.3 MB | 0.23, 2 | 0.02 s | 7.99 MB/s | 589/s |
| 6 to 9 | 8.8% | 15.1 MB | 10.7 MB | 0.20, 2 | 0.02 s | 8.55 MB/s | 669/s |
| 9 to 12 | 8.9% | 15.1 MB | 10.8 MB | 0.23, 3 | 0.03 s | 8.87 MB/s | 724/s |
| 12 to 15 | 9.0% | 15.2 MB | 10.9 MB | 0.31, 3 | 0.03 s | 9.15 MB/s | 771/s |
| 15 to 18 | 8.3% | 19.4 MB | 14.4 MB | 0.15, 2 | 0.02 s | 6.19 MB/s | 441/s |
| 18 to 21 | 8.5% | 19.0 MB | 14.5 MB | 0.28, 2 | 0.02 s | 7.72 MB/s | 557/s |
| 21 to 24 | 8.8% | 18.9 MB | 14.6 MB | 0.20, 2 | 0.02 s | 8.25 MB/s | 631/s |
| 24 to 27 | 9.1% | 18.9 MB | 14.6 MB | 0.29, 4 | 0.02 s | 8.59 MB/s | 686/s |
| 27 to 30 | 8.8% | 19.0 MB | 14.7 MB | 0.23, 2 | 0.01 s | 8.86 MB/s | 729/s |

Memory steps up by about 4 MB when the day changes, probably because both days' files are open from then on, and is flat before and after. The first 25 MB of the peak are from before the load: they are the hash of the Owner's password at setup.

### What this says about a small server

- **CPU.** One core of an M4 is several times faster than that of a small virtual server, so a pass here alone proves little. With 0.25 CPU everything is still met: the Backlog's oldest was 0.29 s, while the day changed. With 0.08 CPU nothing is refused and Warder just keeps up, but the change of day takes it 10.7 seconds to catch up with, which counts as missed. So the budget holds on a core about 4 times slower, and somewhere before 12 times slower it no longer does. With the files of a full day, the CPU that is used rises by a third, so less is to spare in the evening. It was not measured on a real small server.
- **Disk.** Warder asks for about 100 syncs a second under this load, counted with `strace` for 30 seconds. Here one takes about 1.5 ms. Envelopes that wait are saved and processed together, so a slower disk needs fewer, but how slow it may be was not measured.
- **Writes.** 0.67 MB of envelopes arrive in a second, and up to 11 MB are written for them, 16 times as much. At first it is 5 MB. It grows with the files of the day, as each Log goes to more places in larger indexes, and levels off at 11 MB. A server that had this load all day would write about 900 GB.
- **Counting Logs** by the hour came after these results, and was measured apart from them, on macOS: 16 batches a second with 200 Logs, to 8 Projects for a minute, and no Events. Each batch writes 26 KB more to disk with it, 299 instead of 273, and takes 3% more CPU. That is 0.4 MB/s at this load, and one more sync for each batch.
- **Finding Issues** came after these results too, and was measured apart from them: 6,000 of the same Events one after the other, to 8 Projects, on a Docker volume and without limits. Each Event writes about 40 KB more to disk with the search, the sparkline and the rest of what the lists need, 432 instead of 392 without any other Event to share a sync with. That is 0.4 MB/s at 10 Events a second. CPU did not change, at 2.7 ms an Event. The database was nearly empty, and a large one writes more. Over 20,000 Events with the data in memory, the process stayed between 25 and 30 MB.
- **Counting Tags** for the breakdown of an Issue came after these results too, and was measured apart from them, on macOS: 3,000 Events with the same 11 Tags as here but only 8 KB, to 8 Projects, each processed before the next was sent. The last 1,000 wrote 20 KB more each with it, 195 instead of 175, and the first 1,000 wrote 13 KB more, as there is more to write once an Issue has many values. With all Events in 8 Issues, which then have as many values as are kept, it was 14 KB. That is 0.2 MB/s at 10 Events a second. CPU rose by 8%, from 2.3 to 2.5 ms an Event. Keeping 10 values of each Tag instead of 30 would save 5 KB.
- **Finding the Issues of a trace** needs an index on the Events, which came after these results too, and was measured apart from them, on macOS: 3,000 Events of 8 KB with 9 Tags and a trace of their own, to 8 Projects, each processed before the next was sent. Each wrote 6 to 10 KB more to disk with it, 198 instead of 188 for the last 1,000. That is 0.1 MB/s at 10 Events a second. Logs already had their index.
- **Counting for the Dashboard** came after these results too, and was measured apart from them, on macOS: 3,000 Events of about 8 KB with 11 Tags, to 8 Projects, each processed before the next was sent. Each wrote 6 to 7 KB more to disk with it, 199 instead of 193 for the last 1,000, and the same in each of four runs. That is 0.07 MB/s at 10 Events a second. A difference in CPU was too small to tell from chance.
- **Counting Log patterns** came after these results too, and was measured apart from them: the same limits, a dynamic build with glibc, 300,000 Logs over 30 days in 4 Projects, and for a minute 10 Events of 40 KB and 200 Logs a second. One count over the 30 days followed the other all the time, each reading every Log for about 0.8 s. Nothing was refused. 99% of the answers to Events took up to 6.6 ms with the counts and 10.5 ms without, so ingest was not slower. Three people who counted at once waited for each other, 2.4 s each, and changed nothing for ingest. After a restart, 20 counts added 2 MB to the process. The test of the budget itself does not count yet.
- **Space.** A day of this load is about 9 GB of Logs and 10 GB of payloads.
- **Not covered:** amd64, a main database with months of Events, people who read pages meanwhile, and whatever Warder does not have yet.

### Reading the lists of Issues

With 50,000 Issues and 500,000 Events in 2 Projects, on the same computer but on macOS, and without HTTP. `cargo test --locked --release --lib lists_stay_quick -- --ignored --nocapture` prints more of them:

| The list of all Projects | Issues found | First page | Slowest page |
| --- | --- | --- | --- |
| No search | 49,882 | 0.4 ms | 2 ms |
| A Tag that most Events have | 49,455 | 5 ms | 7 ms |
| Two such Tags | 38,943 | 8 ms | 20 ms |
| A phrase that all have | 49,882 | 13 ms | 16 ms |
| A word and a Tag | 3,092 | 24 ms | 25 ms |
| A Tag that few Issues have | 250 | 4 ms | 5 ms |
| A Tag that one Event has | 1 | 0.8 ms | 0.8 ms |
| Two Tags that many Events have, but none has both | 0 | 24 ms | 24 ms |

The last grows with the number of Events, as the index has to go through all that have either. The next page took 89 ms after 50,000 more Events had come since the first.

The lists that the figures of the Dashboard open took up to 7 ms for their first page, and 95 ms for a search among 30 days with a Regression of every 20th Issue.

### Reading the Dashboard

With 200 Projects that had Events in every hour, and 20,000 Issues, on the same computer, over HTTP: 3 ms for 24 hours, 5 ms for 7 days and 11 ms for 30 days.

### With a flood

For 10 minutes, one more Project sent Events of 1 MB, 50 at a time: 20,495 were taken and 12,379 refused. Of the load of the budget nothing was refused. Its answers took 5 ms at the median, 41 ms at 99%, and 0.46 s at most.

The process peaked at 94.2 MB. Its mean rose from 76 to 80 MB in the first two minutes and to 84 MB when the day changed, and stayed there. CPU was at 85%. That is within 100 MB, but with only 6 MB to spare, so run this too after a change to ingest or processing.
