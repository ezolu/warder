# A flood may take the process to 128 MB

The 100 MB of ADR 0016 are for the budget's load: 10 Events and 200 Logs a second. Under it the process peaks near 50 MB. A flood is another load. One Project sends Events of 1 MB as fast as it can, and that fills the room which ingest keeps for what is being received, 32 MB by ADR 0014, and keeps the Backlog full of what waits to be processed. The process then stands at 80 to 96 MB, and for a moment at about 11 MB more when a new UTC day starts under the flood and a dictionary is trained for a Project's Logs (`docs/budget.md`).

So the flood has a limit of its own. With one Project flooding on top of the budget's load, the process stays under 128 MB, a quarter of the machine's memory. The test of the flood fails a release that takes more, as it fails one in which a quiet Project loses anything (ADR 0014) or anything is killed for want of memory.

ADR 0016 stands: under the budget's load, with an Extension too, the process stays under 100 MB.

## Considered Options

- **100 MB with a flood too, by saving memory elsewhere.** The level under a flood has grown with what each Event writes, from 94 MB to over 100, and each new feature would have to give it back. The budget's load, which is what a small server is chosen for, has more than 40 MB to spare.
- **A dictionary trained in less memory.** zstd's trainer takes about 11 MB whatever it is given, and only a call that Rust marks `unsafe` can ask it for smaller tables. No code here is `unsafe`. It would also leave only 3 MB to spare.
- **Less room for ingest than the 32 MB of ADR 0014.** The quiet Projects share that room with the flood, so they would be refused sooner.
- **No limit for the flood.** Nothing would then say when it grows.

## Consequences

- A release has two limits for the process's memory: 100 MB under the budget's load, and 128 MB with a flood.
- Under a flood, 384 MB of the machine are left for the system and its cache of Warder's files, where the budget's load leaves over 400 MB.
- The limit is not a target. What a flood takes is measured with every release, and `docs/budget.md` says what it was.
