/** Whether an option's text holds what is typed. Nothing typed matches every option. */
export declare function matches(option: string, typed: string): boolean;
export interface Combobox {
    /** Takes the script away again. */
    destroy(): void;
}
/**
 * Makes a list of options out of the datalist of an `.ink-combobox`. Choosing one
 * puts it in the input, which then sends `input` and `change`, and sends
 * `ink-choose` from the combobox, whose detail is the value. Options, and the
 * `data-state` of loading or error, can change at any time: the list follows them.
 */
export declare function enhanceCombobox(root: HTMLElement): Combobox;
/** Sets up every combobox in `within` that is not set up yet. */
export declare function enhanceAll(within: ParentNode, selector: string): void;
/**
 * Whether a key pressed is a shortcut written as "Mod+K" or "Control+Shift+P". Mod
 * is Command on Apple's computers and Control elsewhere.
 */
export declare function isShortcut(shortcut: string, event: KeyboardEvent, apple: boolean): boolean;
/** Whether the page runs on one of Apple's computers, where Mod is Command. */
export declare const onApple: () => boolean;
/** A shortcut as aria-keyshortcuts says it, and as it is shown: "Meta+K" and "⌘K", or "Control+K" and "Ctrl+K". */
export declare function describeShortcut(shortcut: string, apple: boolean): {
    aria: string;
    shown: string;
};
