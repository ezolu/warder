// Turns the left and right arrows of radios round where the page reads from right
// to left, which Safari does not do by itself. One listener serves the whole page.
import { turnArrows } from "../../radio-arrows.js";
document.addEventListener("keydown", (event) => {
    if (event.target.matches?.(".ink-radio"))
        turnArrows(event);
});
