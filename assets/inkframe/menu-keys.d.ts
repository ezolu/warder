/** The items a person can reach. */
export declare function menuItems(menu: HTMLElement): HTMLElement[];
/** Moves the focus to the first or the last item. */
export declare function focusItem(menu: HTMLElement, which: "first" | "last"): void;
/** Answers a key pressed in an open menu. */
export declare function menuKeydown(menu: HTMLElement, event: KeyboardEvent): void;
/** Opens the menu from its trigger with the arrows: Down at the first item, Up at the last. */
export declare function triggerKeydown(menu: HTMLElement, event: KeyboardEvent): void;
