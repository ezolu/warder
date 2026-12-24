export interface Placing {
    /** Under the trigger, or over it. It goes to the other side where there is no room. */
    side: "below" | "above";
    /** Lined up with the start of the trigger, or at its middle. */
    align?: "start" | "center";
    /** The page reads from right to left, where the start is the right. */
    rtl?: boolean;
}
interface Edges {
    top: number;
    bottom: number;
    left: number;
    right: number;
}
interface Size {
    width: number;
    height: number;
}
/** Where the overlay's top-left corner goes, in the coordinates of the viewport. */
export declare function placeBeside(trigger: Edges, overlay: Size, viewport: Size, { side, align, rtl }: Placing): {
    x: number;
    y: number;
};
/**
 * Places an overlay of the top layer beside `trigger`, and again whenever the page
 * scrolls or changes size, until the function it gives back is called.
 */
export declare function anchorTo(overlay: HTMLElement, trigger: Element, placing: Placing): () => void;
/**
 * Stops placing an overlay. Call it when one that may be open leaves the page, since
 * an overlay taken out of the page while it is open says nothing of closing.
 */
export declare function release(overlay: HTMLElement): void;
/**
 * What a popover, a menu or a tooltip does as it opens or closes, called from its
 * `beforetoggle` event. Opening, its trigger says it is open, unless `expands` is
 * false, as for a tooltip, which only describes it, and the overlay goes beside it.
 * Closing with the focus in it, the focus goes back to the trigger.
 */
export declare function followToggle(overlay: HTMLElement, trigger: Element | null, open: boolean, placing: Placing, expands?: boolean): void;
/** The button that opens a popover by its id, as popovertarget names it. */
export declare function triggerOf(overlay: HTMLElement): HTMLElement | null;
export {};
