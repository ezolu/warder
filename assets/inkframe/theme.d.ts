/** What an app sets to make InkFrame its own. It is kept as JSON. */
export interface Theme {
    /** The app's name, as people read it. */
    name: string;
    /**
     * The app's mark, shown beside its name: a file, addressed from the styles
     * that are made, or a data:image address. A pair has one for light surfaces
     * and one for dark.
     */
    logo?: string | Pair;
    /**
     * The colour of the main action, as #rrggbb. In Light it is used as it is,
     * and Dark has a lighter one made from it. A pair is used as it is in both.
     */
    accent?: string | Pair;
    /** "system" for the fonts of a person's computer, or the name of a family that the app serves. */
    fonts?: {
        heading?: string;
        body?: string;
        code?: string;
    };
}
export interface Pair {
    light: string;
    dark: string;
}
/** Something that the format of a theme does not allow. */
export interface ThemeProblem {
    /** Where: "accent.dark", or nothing for the theme as a whole. */
    at: string;
    message: string;
}
/** Two colours that meet on a screen without the contrast WCAG 2.2 AA asks of them. */
export interface ContrastProblem {
    appearance: Appearance;
    /** The colour of the text, the icon or the edge, as in the token --ink-color-<front>. */
    front: string;
    /** The colour behind it. */
    back: string;
    ratio: number;
    target: number;
}
type Appearance = keyof Pair;
type Colours = Record<string, string>;
/** Everything that is wrong with the format of what may be a theme. None: it is a Theme. */
export declare function themeProblems(value: unknown): ThemeProblem[];
/** Each pair of colours that a theme leaves without enough contrast. Its format must be right. */
export declare function contrastProblems(theme: Theme): ContrastProblem[];
/** The colours that a theme changes, named as the tokens are without "color-". */
export declare function themeColors(theme: Theme): Record<Appearance, Colours>;
/**
 * A theme as a stylesheet, to load beside InkFrame's. Colours without enough
 * contrast do not stop it, so that they can be looked at: ask contrastProblems.
 */
export declare function themeCss(theme: Theme): string;
export {};
