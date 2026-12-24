/** What goes wrong breaks in; good news waits until the screen reader is done. */
export function urgencyOf(status) {
    return status === "warning" || status === "error" ? "assertive" : "polite";
}
/** The role of a message that is on the page, which a screen reader says as urgently. */
export function roleOf(status) {
    return urgencyOf(status) === "assertive" ? "alert" : "status";
}
