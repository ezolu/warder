/**
 * How soon it is said. "polite" waits until the screen reader has finished what it
 * is saying, and suits most news. "assertive" breaks in, and is for what has gone
 * wrong or must be dealt with at once.
 */
export type Urgency = "polite" | "assertive";
/**
 * Has a screen reader say what happened to a control, without moving the focus.
 * It is said inside the control's dialog, if it is in one: the page behind an
 * open dialog is silent. A message that is also shown, such as a toast, is said
 * this way too, so that it is heard once, whenever it was added to the page.
 */
export declare function announce(message: string, control: Element, urgency?: Urgency, 
/**
 * Said from inside `control` itself, which goes wherever it is moved: the toaster,
 * which goes back to the page as the dialog it was in closes.
 */
inside?: boolean): void;
