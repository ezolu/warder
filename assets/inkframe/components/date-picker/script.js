// Makes each .ink-date-picker take a date typed in the page's language, and opens its
// calendar from its button. Without this script the field is the browser's own date
// input, which sends the same value. Date pickers that are added later are made too.
import { enhanceDatePicker } from "../../date-picker.js";
const enhanceAll = () => {
    for (const root of document.querySelectorAll(".ink-date-picker:not([data-ready])")) {
        enhanceDatePicker(root);
    }
};
enhanceAll();
new MutationObserver(enhanceAll).observe(document.documentElement, {
    childList: true,
    subtree: true,
});
