import type { Urgency } from "./announce.ts";
export type Status = "success" | "information" | "warning" | "error";
/** What goes wrong breaks in; good news waits until the screen reader is done. */
export declare function urgencyOf(status: string | undefined): Urgency;
/** The role of a message that is on the page, which a screen reader says as urgently. */
export declare function roleOf(status: Status): "alert" | "status";
