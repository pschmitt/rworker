"use strict";

// The SSH terminal document, shown in an iframe of the console. It reads the
// operator token from the console's session storage (same origin).
const $ = (id) => document.getElementById(id);

function el(tag, className) {
  const node = document.createElement(tag);
  if (className) node.className = className;
  return node;
}

try {
  const theme = JSON.parse(localStorage.getItem("rworker.prefs") || "{}").theme;
  if (["system", "dark", "light"].includes(theme)) document.documentElement.dataset.theme = theme;
} catch { /* Storage disabled. */ }

function keyButton(label, onClick, title) {
  const node = el("button");
  node.type = "button";
  node.textContent = label;
  node.title = title;
  node.setAttribute("aria-label", title);
  node.addEventListener("click", onClick);
  return node;
}

function openTerminal(worker, token) {
  const screen = $("terminal-screen");
  const status = $("terminal-status");
  if (typeof Terminal === "undefined" || typeof FitAddon === "undefined") {
    status.textContent = "The terminal component did not load. Close this and try again.";
    return;
  }
  const terminal = new Terminal({
    fontFamily: '"JetBrains Mono", "IBM Plex Mono", ui-monospace, monospace',
    cursorBlink: true,
    scrollback: 2000,
    theme: { background: "#101419", foreground: "#e8ecf5", cursor: "#9dcfff" },
  });
  const fit = new FitAddon.FitAddon();
  terminal.loadAddon(fit);
  status.textContent = "Connecting…";
  terminal.open(screen);
  fit.fit();

  const url = new URL("/v1/ui/follow/ssh/" + encodeURIComponent(worker), location.href);
  url.protocol = url.protocol === "https:" ? "wss:" : "ws:";
  const socket = new WebSocket(url);
  socket.binaryType = "arraybuffer";
  let ready = false;
  // The console asks before closing a live session.
  window.terminalLive = () => ready;
  const dimensions = () => ({ cols: Math.min(terminal.cols, 512), rows: Math.min(terminal.rows, 256) });
  socket.onopen = () => {
    socket.send(JSON.stringify({ token, size: dimensions() }));
  };
  let failed = false;
  socket.onmessage = ({ data }) => {
    if (typeof data === "string") {
      status.textContent = data;
      ready = data === "SSH session opened.";
      failed = !ready;
      if (ready) socket.send(JSON.stringify(dimensions()));
    } else {
      terminal.write(new Uint8Array(data));
    }
  };
  socket.onerror = () => {
    failed = true;
    status.textContent = "Could not connect to the SSH terminal. The console may be at its session limit, or your sign-in expired; close this and try again.";
  };
  socket.onclose = () => {
    if (!failed) status.textContent = ready ? "Disconnected" : "SSH connection closed.";
    ready = false;
    terminal.options.disableStdin = true;
  };

  const encode = new TextEncoder();
  function input(bytes) {
    if (!ready || socket.readyState !== WebSocket.OPEN) return;
    if (socket.bufferedAmount + bytes.length > 512 * 1024) {
      status.textContent = "SSH connection is too slow.";
      failed = true;
      socket.close();
      return;
    }
    for (let i = 0; i < bytes.length; i += 16384) socket.send(bytes.subarray(i, i + 16384));
  }
  let sticky = false;
  const keys = $("term-keys");
  const sendKeys = (sequence) => { input(encode.encode(sequence)); terminal.focus(); };
  const setSticky = (on) => { sticky = on; keys.querySelector("[data-ctrl]")?.setAttribute("aria-pressed", String(on)); };
  keys.replaceChildren();
  for (const [label, sequence, title] of [
    ["Esc", "\x1b", "Escape"], ["Tab", "\t", "Tab"], ["Ctrl", null, "Hold Ctrl for the next key"], "-",
    ["^C", "\x03", "Interrupt (Ctrl+C)"], ["^D", "\x04", "End of input (Ctrl+D)"], ["^Z", "\x1a", "Suspend (Ctrl+Z)"],
    ["^L", "\x0c", "Clear screen (Ctrl+L)"], ["^U", "\x15", "Delete to line start (Ctrl+U)"], ["^W", "\x17", "Delete word (Ctrl+W)"],
    ["^R", "\x12", "Search history (Ctrl+R)"], ["^A", "\x01", "Line start (Ctrl+A)"], ["^E", "\x05", "Line end (Ctrl+E)"], "-",
    ["←", "\x1b[D", "Left"], ["↑", "\x1b[A", "Up"], ["↓", "\x1b[B", "Down"], ["→", "\x1b[C", "Right"],
  ]) {
    if (label === "-") { const sep = el("span", "sep"); keys.append(sep); continue; }
    const key = keyButton(label, () => sequence ? sendKeys(sequence) : (setSticky(!sticky), terminal.focus()), title);
    key.tabIndex = -1;
    key.addEventListener("mousedown", (event) => event.preventDefault());
    if (!sequence) { key.dataset.ctrl = ""; key.setAttribute("aria-pressed", "false"); }
    keys.append(key);
  }
  terminal.onData((data) => {
    if (sticky && data.length === 1) {
      const code = data.toUpperCase().charCodeAt(0);
      setSticky(false);
      if (code >= 64 && code <= 95) { input(Uint8Array.of(code - 64)); return; }
    }
    input(encode.encode(data));
  });
  terminal.onBinary((data) => input(Uint8Array.from(data, (char) => char.charCodeAt(0))));
  terminal.onResize(() => {
    if (ready && socket.readyState === WebSocket.OPEN) socket.send(JSON.stringify(dimensions()));
  });
  const capture = $("terminal-fullscreen");
  const page = document.documentElement;
  const showCapture = () => {
    const on = document.fullscreenElement === page;
    capture.setAttribute("aria-pressed", String(on));
    capture.classList.toggle("on", on);
    capture.querySelector("span").textContent = on ? "Capturing keys" : "Capture all keys";
    if (on) status.textContent = navigator.keyboard?.lock ? "All keys go to the terminal. Hold Esc to leave." : "Full screen. This browser keeps some shortcuts; use the key bar for those. Press Esc to leave.";
    else if (ready) status.textContent = "SSH session opened.";
  };
  capture.onclick = async () => {
    try {
      if (document.fullscreenElement) await document.exitFullscreen();
      else {
        await page.requestFullscreen();
        await navigator.keyboard?.lock?.();
      }
    } catch { /* Full screen or keyboard lock refused. */ }
    terminal.focus();
  };
  document.addEventListener("fullscreenchange", showCapture);
  showCapture();
  new ResizeObserver(() => fit.fit()).observe(screen);
  // The console removes the frame when its dialog closes.
  addEventListener("pagehide", () => {
    navigator.keyboard?.unlock?.();
    socket.onopen = socket.onmessage = socket.onerror = socket.onclose = null;
    socket.close();
  });
  terminal.focus();
}

const worker = new URLSearchParams(location.search).get("worker") || "";
let token = "";
try { token = sessionStorage.getItem("rworker.operator") || ""; } catch { /* Storage disabled. */ }
if (/^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$/.test(worker)) openTerminal(worker, token);
else $("terminal-status").textContent = "No worker selected.";
