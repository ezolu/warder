export type Declaration = readonly [property: string, value: string];
/** On the page's html element, when its person has chosen Light or Dark. System has none. */
export declare const chosen: (appearance: "light" | "dark") => string;
/**
 * Declarations that follow the system until Light or Dark is chosen. They are
 * for the page itself, or for what `within` selects in it.
 */
export declare function appearanceCss(light: Declaration[], dark: Declaration[], within?: string): string;
export declare function rule(selector: string, declarations: Declaration[], indent?: string): string;
