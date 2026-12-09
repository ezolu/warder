# The budget, measured

Every release must fit 1 CPU and 512 MB of memory (`adr/0016-every-release-fits-one-cpu-and-512-mb.md`). This is how that is measured, and what came out.

## Measure it

It needs Docker with cgroup v2, and about 12 minutes:

```sh
cargo test --locked budget::the_release -- --ignored --nocapture
```

It prints the tables below, and fails if any part of the budget is missed. Let nothing else that is heavy run meanwhile. These change it:

| Setting | What it does |
| --- | --- |
| `MINUTES=30` | How long the load runs. It is 10 without this. |
| `CPUS=0.25` | Gives Warder less than 1 CPU, to see how much is to spare. A release is judged without this. |
| `HOURS=23` | First stores the Logs of that many hours of the day, without limits. Then Warder is started again with them, and nothing of its files in the system's cache. 23 hours take an hour, 10 GB of disk and some 500 GB of writes. |

`cargo test --locked budget::a_flood -- --ignored --nocapture` runs the same load while one more Project sends Events of 1 MB, 50 at a time, as fast as it can. It takes `MINUTES` (2 without it) and `CPUS`.

## What runs

- **Warder** is the release build as a static binary with musl and its allocator, built by the `Dockerfile` at the root of the repository, which builds releases. Its container has one processor (`--cpuset-cpus=0 --cpus=1`), 512 MB and no swap. Its data is on a Docker volume.
- **The load** comes from the test's process, outside those limits: in every second 10 Events at random moments, and 200 Logs. They come from 40 processes of 8 Projects, the largest with 12 times the processes of the smallest. Nobody waits for an answer before sending the next, and nothing is sent twice.
- **Events** have 8 to about 300 KB, and 40 KB on average, before the SDK compresses them. Each application has 2,000 errors, of which a few come all the time and most hardly ever. Stack frames, source lines, variables, breadcrumbs and ids vary, and gzip makes the payloads about 3.3 times smaller.
- **Logs** have about 1.5 KB each, with up to about 25 Attributes. Three of four processes send theirs every 5 seconds, and the fourth sends a few every second. Without `HOURS`, a new UTC day starts halfway through the run, so that every Project gets a new file and a new dictionary at once.
- **Compression** is what each SDK does: gzip, brotli, or none.
- **The observer** is a container of its own without limits, which reads what the kernel says about Warder's process and cgroup every second, and looks into the Backlog.

To load Warder with something new, add it to `Load` in `tests/suite/budget.rs`. Nobody opens pages during the run yet.

**Memory of the process** is all of its memory that is resident: anonymous memory, which is what Warder allocates, and pages of files that are mapped into it, which are the program itself and SQLite's shared indexes. The peak is the kernel's own (`VmHWM`), so nothing between two samples is missed. The system's cache of the files that Warder reads and writes is not in it. That counts towards the 512 MB, and the kernel takes it back when memory is needed.

**The Backlog does not keep growing** if nothing in it is ever older than 5 seconds, and it is empty after the load.

**No measurable CPU** is less than 10 µs a second. An idle server is watched for 60 seconds, from 45 seconds after the load.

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
