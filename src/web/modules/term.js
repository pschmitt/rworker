import { $, el } from "./dom.js";

// Whether the open terminal has a live SSH session (asks before closing it).
export const terminalLive = () => Boolean($("terminal-frame")?.contentWindow?.terminalLive?.());

export function closeTerminal() {
  const dialog = $("terminal-dialog");
  if (!dialog.open) return;
  if (terminalLive() && !confirm("Close the SSH session?")) return;
  dialog.close();
}

// The terminal runs in its own document (/terminal) inside the dialog, so
// xterm.js and its inline styles stay out of the console's strict policy.
export function openTerminal(row) {
  if ($("terminal-dialog").open) return;
  const dialog = $("terminal-dialog");
  const frame = el("iframe");
  frame.id = "terminal-frame";
  frame.title = "SSH terminal for " + row.name;
  frame.setAttribute("allow", "fullscreen; keyboard-map");
  frame.src = "/terminal?worker=" + encodeURIComponent(row.name);
  frame.addEventListener("load", () => frame.contentWindow?.focus());
  $("terminal-title").textContent = row.name;
  dialog.querySelector("#terminal-frame")?.remove();
  dialog.append(frame);
  dialog.showModal();
  dialog.addEventListener("close", () => frame.remove(), { once: true });
}
