/** One key, as it is seen and as a screen reader says it. */
export interface ShortcutKey {
    shown: string;
    said: string;
}
/** The keys of a shortcut such as "Mod+Shift+K", on Apple's computers or another. */
export declare function shortcutKeys(keys: string, onApple: boolean): ShortcutKey[];
/** Whether the person is on a Mac, an iPhone or an iPad. */
export declare function onApple(): boolean;
/** Fills a kbd with the class ink-shortcut with the keys its data-keys names. */
export declare function showShortcut(shortcut: HTMLElement, apple?: boolean): void;
