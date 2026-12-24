# An Extension uses InkFrame, and a named part of `app.css`

Supersedes ADR 0019 in part: what an Extension's pages may use of the core's styles, and the names of a banner's tones.

ADR 0019 lets an Extension's pages use the core's classes, all of them. With InkFrame (ADR 0029) most of those classes go. From the release that carries the move, an Extension's pages may use:

- **InkFrame's classes and tokens**, as its catalogue describes them. The catalogue of the version that Warder has is in `assets/inkframe/`.
- **A short list of Warder's own classes**, for parts that InkFrame lacks and that an Extension needs too: names and values, rows of settings, sections that open, and figures. They are in one marked section at the top of `app.css`, which is the list.

Everything else in `app.css` is the core's alone, and may change without a word. The names that an Extension may use can also change in any release, and then the release notes say so. No old name is kept beside a new one.

**Icons** stay as they were: those in the core's `icons.svg`, which holds only what Warder uses, or the Extension's own file.

**Tones.** A banner's tones take InkFrame's names in the code as well: `Tone::Info` becomes `Tone::Information`, and `Tone::Destructive` becomes `Tone::Error`. Nothing else that an Extension answers for the five places changes.

## Considered Options

- **All of `app.css`, as before.** Every change to a page of the core could break a page of an Extension.
- **InkFrame only.** Each Extension would draw again the parts that InkFrame lacks, and they would drift from the core's.
- **Keep the old classes for one release.** Two designs in one stylesheet, for pages that have to be written again anyway.
- **Keep the tones' names, and translate them when the banner is drawn.** Two names for one thing. The new names also make an Extension that has a banner of either tone fail to compile until it is changed, instead of showing pages without their styles.

## Consequences

- A class of the core that an Extension turns out to need is moved into the marked section first, which takes a release.
- Nothing in the core notices when an Extension uses a name that does not exist. The page is drawn without the style or the icon.
- An Extension's stylesheet is outside InkFrame's layers, as `app.css` is, so its rules win over InkFrame's too. It should style only classes of its own.
