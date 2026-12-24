export type Appearance = "light" | "dark" | "system";
/** What the person has chosen: System until they choose. */
export declare function getAppearance(): Appearance;
/** Applies a choice at once and keeps it for later visits. System removes it. */
export declare function setAppearance(appearance: Appearance): void;
/** Calls back after each choice, in this tab or another. Returns what stops it. */
export declare function onAppearanceChange(listener: () => void): () => void;
