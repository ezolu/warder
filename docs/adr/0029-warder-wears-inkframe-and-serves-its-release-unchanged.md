# Warder wears InkFrame, and serves its release unchanged

Warder's pages take the design of InkFrame (https://inkframe.ezolu.com), an MIT-licensed design system with a release in plain HTML and CSS: its frame, controls, fonts and spacing, in Warder's own accent. Only the look changes. Every page does what it did, at the same address, and works without JavaScript. All pages move in one release, so nobody meets two designs. The first version taken is 1.0.0.

**Files.** The whole HTML release is in `assets/inkframe/`, as it was unpacked and never edited. A later version replaces the folder as a whole. Warder's name, accent and logos are in `assets/theme/`, with the `theme.css` that InkFrame's command makes from them. That command needs Node.js on the computer of whoever changes the theme. Neither the build nor the server needs it.

**The binary** holds only what a page can ask for: `inkframe.css`, `base.css`, the theme, and the Latin fonts. Warder still serves everything itself, under addresses that change with the content.

**Styles.** Pages load all of `inkframe.css`, about 150 KB. Warder compresses its stylesheets and scripts once and keeps the result in memory, which makes that file about 26 KB to send. `app.css` holds only what InkFrame lacks: charts, the timeline of runs, lists of names and values, sections that open, stack traces and rows of Logs. They are drawn with InkFrame's tokens and stay in Warder.

**English only.** Warder's interface is in English, and no other language is planned for now. So InkFrame's Arabic font is not in the binary, and `app.css` names the three font families without it, or a browser would ask for it wherever an Event holds Arabic text. The fonts keep their accented Latin letters, which names have. Any other script in an Event, a Log or a name is still shown, in the system's font.

**Scripts.** None of InkFrame's are used. Menus and confirmations stay `<details>`, and the choice of theme stays a form with three buttons. Warder's own scripts stay on the pages that had them.

**The content security policy** gains `font-src 'self'` on every page. Nothing else in it changes.

**Light, dark and system.** The server writes the choice from its cookie into `data-ink-appearance` on the `html` element, and leaves the attribute out for the system's. InkFrame's own script for this, which keeps the choice in the browser's storage, is not used.

**Icons** stay in one file, `icons.svg`, with only those that Warder uses. Their drawings come from InkFrame's folder, so that all are of one version of Lucide.

**Licences.** InkFrame's fonts are under the SIL Open Font License 1.1, which ADR 0004 does not list. `OFL-1.1` is allowed for font files only, never for code: it lets a font be shipped inside software of any licence if its own licence goes with it. The page that had the icons' licence now has those of InkFrame, the fonts and the icons, and its link says "Licences".

**Checks.** `scripts/check-assets` no longer computes contrast. InkFrame checks the pairs of its tokens, and its command refuses an accent that is too close to what is behind it. The script refuses a colour written into `app.css`, except those of a QR code, and a token that does not exist. `app.css` keeps a size limit of its own, and InkFrame's files in the binary have one together, 400 KB.

## Considered Options

- **Keep only the files that are used.** Less in the repository, but they are chosen again at each version, and one that is forgotten shows only in a browser.
- **A stylesheet of only the components that are used.** About 110 KB instead of 150, and 18 KB instead of 26 once compressed, for a list that each new page may have to change.
- **The system's fonts.** Nothing more to serve and no change to the policy, but the headings and text would not look like InkFrame's.
- **All of InkFrame's fonts.** The Arabic one is 166 KB, nearly as much as the others together, for an interface that is only in English.
- **InkFrame's scripts for menus, dialogs and copying.** Each page would have to allow scripts, and what they do would still have to work without them.
- **Write each icon into the page,** as InkFrame's examples do. The same drawing would be sent many times in a long list.

## Consequences

- The binary grows by about 0.4 MB. The gate of the release that carries the move shows what it does to memory (ADR 0016).
- InkFrame's rules are in cascade layers, so any rule of `app.css` wins over them. `app.css` may therefore not style plain elements such as `button`, `input` or `a`, as it did.
- InkFrame's controls that need a script cannot be used as they come.
- A pair of colours that InkFrame does not list is checked by nobody but the browser tests, which look at text alone. Use the pairs that it lists.
- The classes that an Extension's pages use change with the move (ADR 0019), and the notes of that release say so.
- An interface in another language is a new decision. One in Arabic script also needs the font that is left out.
