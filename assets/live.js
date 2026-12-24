// The Stream view of Logs, templates/logs/stream.html: puts new Logs into the list as they arrive.
// Warder sends them as rows of HTML, like those that the page came with (src/pages/logs/live.rs).

// How many Logs stay. The oldest go first, so that the page never gets slow.
const MOST = 500;

const view = document.querySelector("[data-live]");
const find = (name) => view.querySelector(name);
const [pause, reload, status, note, empty, list] = ["pause", "reload", "status", "note", "empty", "logs"].map((name) =>
  find(`[data-${name}]`),
);

// The connection, while there is one. The browser opens it again by itself if it breaks.
let source;
let isPaused = false;

const position = (row) => row.firstElementChild.dataset.position;

// Puts each row where it belongs in time, as Logs can come late. Returns whether one was there already.
function add(html) {
  const template = document.createElement("template");
  template.innerHTML = html;
  let next = list.firstElementChild;
  let hadOne = false;
  for (const row of [...template.content.children]) {
    while (next && position(next) > position(row)) next = next.nextElementSibling;
    if (next && position(next) === position(row)) hadOne = true;
    else list.insertBefore(row, next);
  }
  while (list.children.length > MOST) list.lastElementChild.remove();
  list.hidden = !list.children.length;
  empty.hidden = !list.hidden;
  return hadOne;
}

// `isLive` puts a dot in front of it.
function say(text, isLive = false) {
  if (status.textContent !== text) status.textContent = text;
  status.toggleAttribute("data-is-live", isLive);
}

function close() {
  source?.close();
  source = undefined;
}

function open() {
  if (source || isPaused || document.hidden) return;
  say("Connecting…");
  source = new EventSource(view.dataset.live);
  source.onopen = () => {
    pause.hidden = false;
    reload.hidden = true;
    say("Live. New Logs show here as they arrive.", true);
  };
  source.onmessage = ({ data }) => {
    const message = JSON.parse(data);
    const hadOne = add(message.rows);
    if (message.note && !(message.noteIfNew && hadOne)) {
      note.querySelector("span").textContent = message.note;
      note.hidden = false;
    }
  };
  source.onerror = () => {
    if (source.readyState !== EventSource.CLOSED) return say("The connection was lost. Trying again…");
    // Warder refused: the person is signed out, for example. The page says why once it is loaded again.
    pause.hidden = true;
    reload.hidden = false;
    say("New Logs no longer show here. Reload the page to go on.");
  };
}

pause.addEventListener("click", () => {
  isPaused = !isPaused;
  pause.textContent = isPaused ? "Continue" : "Pause";
  if (!isPaused) return open();
  close();
  say("Paused. Continue to see the newest Logs.");
});

// A browser has only a few connections to one server for all its tabs, so a tab that nobody sees uses none.
document.addEventListener("visibilitychange", () => (document.hidden ? close() : open()));
addEventListener("pagehide", close);
addEventListener("pageshow", open);

pause.hidden = false;
reload.hidden = true;
open();
