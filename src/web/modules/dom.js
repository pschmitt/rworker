import { shared } from "./state.js";

export const $ = (id) => document.getElementById(id);

export const root = document.documentElement;

const SVG_NS = "http://www.w3.org/2000/svg";

export const narrow = matchMedia("(max-width: 1180px)");

// DOM helpers
export function el(tag, className, ...children) {
  const node = document.createElement(tag);
  if (className) node.className = className;
  for (const child of children) {
    if (child == null || child === false) continue;
    node.append(child instanceof Node ? child : String(child));
  }
  return node;
}

export function icon(name, extra = "") {
  const svg = document.createElementNS(SVG_NS, "svg");
  svg.setAttribute("class", "i" + (extra ? " " + extra : ""));
  svg.setAttribute("aria-hidden", "true");
  const use = document.createElementNS(SVG_NS, "use");
  use.setAttribute("href", "#i-" + name);
  svg.append(use);
  return svg;
}

export function button(label, onClick, { cls = "btn", ic, title, aria } = {}) {
  const node = el("button", cls);
  node.type = "button";
  if (ic) node.append(icon(ic));
  if (label) node.append(el("span", null, label));
  if (title) node.title = title;
  if (aria) node.setAttribute("aria-label", aria);
  if (onClick) node.addEventListener("click", onClick);
  return node;
}

export function iconButton(ic, label, onClick, cls = "btn quiet sm icon") {
  return button(null, onClick, { cls, ic, title: label, aria: label });
}

// Toasts replace the old banner notices: they never move the page.
export function toast(message, { tone = "ok", detail, actions = [], timeout = 5000 } = {}) {
  const node = el("div", "toast");
  let timer;
  const close = () => { clearTimeout(timer); node.remove(); };
  const arm = (ms) => { clearTimeout(timer); if (ms) timer = setTimeout(close, ms); };
  const build = (text, opts) => {
    const tone = opts.tone || "ok";
    node.className = "toast" + (tone === "error" ? " error" : tone === "busy" ? " busy" : "");
    node.setAttribute("role", tone === "error" ? "alert" : "status");
    const msg = el("div", "msg", text);
    if (opts.detail) msg.append(el("small", null, opts.detail));
    node.replaceChildren(icon(tone === "error" ? "alert" : tone === "busy" ? "loader" : tone === "info" ? "info" : "check", tone === "busy" ? "spin" : ""), msg);
    for (const action of opts.actions || []) node.append(button(action.label, () => { close(); action.run(); }, { cls: "btn quiet sm" }));
    node.append(iconButton("x", "Dismiss", close));
    arm(opts.timeout ?? (tone === "error" ? 9000 : tone === "busy" ? 0 : 5000));
  };
  build(message, { tone, detail, actions, timeout });
  node.addEventListener("mouseenter", () => clearTimeout(timer));
  node.addEventListener("mouseleave", () => { if (!node.classList.contains("busy")) arm(4000); });
  const stack = $("toasts");
  stack.append(node);
  while (stack.children.length > 4) stack.firstElementChild.remove();
  return { close, update: (text, opts = {}) => build(text, opts) };
}

export function fail(message) {
  return toast(message, { tone: "error" });
}

export function connection(label, kind = "") {
  if ($("connection").textContent !== label) $("connection").textContent = label;
  $("signal").className = "signal" + (kind ? " " + kind : "");
}

export function glyph(char, cls = "") {
  const node = el("span", "glyph" + (cls ? " " + cls : ""), char);
  node.setAttribute("aria-hidden", "true");
  return node;
}

export function emptyState(ic, message, extra) {
  const node = el("div", "empty", icon(ic, ic === "loader" ? "spin" : ""), el("p", null, message));
  if (extra) node.append(extra);
  return node;
}

export async function copy(value) {
  try {
    await navigator.clipboard.writeText(value);
    toast("Copied to the clipboard.", { timeout: 2200 });
  } catch {
    fail("Could not access the clipboard.");
  }
}

export function download(text, filename) {
  const link = el("a");
  link.href = URL.createObjectURL(new Blob([text], { type: "text/plain" }));
  link.download = filename.replace(/[^A-Za-z0-9._-]/g, "_");
  document.body.append(link);
  link.click();
  link.remove();
  setTimeout(() => URL.revokeObjectURL(link.href), 1000);
}

export function closeMenu() {
  if (!shared.menuState) return;
  shared.menuState.menu.remove();
  shared.menuState.scrim.remove();
  shared.menuState = undefined;
}

export function openMenu(anchor, items, point) {
  closeMenu();
  const scrim = el("div", "menu-scrim");
  const menu = el("div", "menu");
  menu.setAttribute("role", "menu");
  for (const item of items) {
    if (item === "-") { menu.append(el("hr")); continue; }
    const entry = el("button", item.danger ? "danger-quiet" : "", icon(item.icon), el("span", null, item.label), item.hint ? el("small", null, item.hint) : null);
    entry.type = "button";
    entry.setAttribute("role", "menuitem");
    entry.addEventListener("click", () => { closeMenu(); anchor.focus({ preventScroll: true }); item.run(); });
    menu.append(entry);
  }
  scrim.addEventListener("click", closeMenu);
  menu.addEventListener("keydown", (event) => {
    const entries = [...menu.querySelectorAll("button")];
    const index = entries.indexOf(document.activeElement);
    if (event.key === "Escape") { event.preventDefault(); closeMenu(); anchor.focus(); }
    if (event.key === "ArrowDown") { event.preventDefault(); entries[(index + 1) % entries.length].focus(); }
    if (event.key === "ArrowUp") { event.preventDefault(); entries[(index - 1 + entries.length) % entries.length].focus(); }
    if (event.key === "Tab") closeMenu();
  });
  document.body.append(scrim, menu);
  const box = point ? { top: point.y, bottom: point.y, right: point.x + menu.offsetWidth } : anchor.getBoundingClientRect();
  const top = box.bottom + (point ? 2 : 6) + menu.offsetHeight > innerHeight - 8 ? box.top - menu.offsetHeight - (point ? 2 : 6) : box.bottom + (point ? 2 : 6);
  menu.style.top = Math.max(8, top) + "px";
  menu.style.left = Math.min(Math.max(8, box.right - menu.offsetWidth), innerWidth - menu.offsetWidth - 8) + "px";
  shared.menuState = { menu, scrim };
  menu.querySelector("button")?.focus();
}

// Dropdowns: a button showing the chosen option and a searchable list with
// icons, details and groups. Options: {value, label, sub, glyph, glyphCls,
// icon, meta (text or node), group, mono}.
function optionParts(option, compact) {
  const parts = [];
  if (option.glyph) parts.push(glyph(option.glyph, option.glyphCls || ""));
  else if (option.icon) parts.push(icon(option.icon, option.iconCls || ""));
  const text = el("span", "dd-text", el("span", "dd-label" + (option.mono ? " mono" : ""), option.label ?? ""));
  if (!compact && option.sub) text.append(el("span", "dd-sub", option.sub));
  parts.push(text);
  if (!compact && option.meta) parts.push(option.meta instanceof Node ? option.meta.cloneNode(true) : el("span", "dd-meta", option.meta));
  return parts;
}

export function dropdown({ label, placeholder = "", onChange, searchPlaceholder = "Search" }) {
  const trigger = el("button", "btn sm dropdown");
  trigger.type = "button";
  trigger.setAttribute("aria-haspopup", "listbox");
  trigger.setAttribute("aria-label", label);
  let options = [];
  let value = "";
  const paint = () => {
    const chosen = options.find((option) => option.value === value);
    trigger.replaceChildren(...optionParts(chosen || { label: placeholder, icon: "chev-r" }, true), icon("chev-d", "caret"));
    trigger.title = chosen?.sub ? `${chosen.label} · ${chosen.sub}` : chosen?.label || placeholder;
  };
  trigger.addEventListener("click", () => openDropdown(trigger, options, value, (chosen) => {
    value = chosen;
    paint();
    onChange(chosen);
  }, searchPlaceholder));
  trigger.setOptions = (next) => { options = next; paint(); };
  trigger.setValue = (next) => { value = next ?? ""; paint(); };
  paint();
  return trigger;
}

function openDropdown(anchor, options, current, choose, searchPlaceholder) {
  closeMenu();
  const scrim = el("div", "menu-scrim");
  const panel = el("div", "menu dropdown-panel");
  const searchable = options.length > 6;
  const input = el("input");
  input.type = "search";
  input.placeholder = searchPlaceholder;
  input.setAttribute("aria-label", searchPlaceholder);
  const list = el("div", "dd-list");
  list.setAttribute("role", "listbox");
  let shown = [];
  let active = 0;
  const highlight = () => {
    list.querySelectorAll(".dd-option").forEach((node, index) => node.setAttribute("aria-selected", String(index === active)));
    list.querySelectorAll(".dd-option")[active]?.scrollIntoView({ block: "nearest" });
  };
  const fill = () => {
    const query = input.value.trim().toLowerCase();
    shown = options.filter((option) => !query || [option.label, option.sub, option.group, option.search].filter(Boolean).join(" ").toLowerCase().includes(query));
    list.replaceChildren();
    let group;
    shown.forEach((option, index) => {
      if (option.group && option.group !== group) {
        group = option.group;
        list.append(el("div", "dd-group", group));
      }
      const node = el("button", "dd-option" + (option.value === current ? " current" : ""), ...optionParts(option, false));
      node.type = "button";
      node.setAttribute("role", "option");
      node.addEventListener("click", () => { closeMenu(); anchor.focus({ preventScroll: true }); choose(option.value); });
      node.addEventListener("mousemove", () => { if (active !== index) { active = index; highlight(); } });
      list.append(node);
    });
    if (!shown.length) list.append(el("div", "dd-empty", "Nothing matches."));
    active = Math.max(0, shown.findIndex((option) => option.value === current));
    highlight();
  };
  const keys = (event) => {
    if (event.key === "ArrowDown") { event.preventDefault(); active = Math.min(shown.length - 1, active + 1); highlight(); }
    else if (event.key === "ArrowUp") { event.preventDefault(); active = Math.max(0, active - 1); highlight(); }
    else if (event.key === "Enter") { event.preventDefault(); const option = shown[active]; if (option) { closeMenu(); anchor.focus(); choose(option.value); } }
    else if (event.key === "Escape") { event.preventDefault(); closeMenu(); anchor.focus(); }
    else if (event.key === "Tab") closeMenu();
  };
  input.addEventListener("input", fill);
  panel.addEventListener("keydown", keys);
  if (searchable) panel.append(el("div", "dd-search", icon("search"), input));
  panel.append(list);
  scrim.addEventListener("click", closeMenu);
  document.body.append(scrim, panel);
  fill();
  const box = anchor.getBoundingClientRect();
  panel.style.minWidth = Math.max(box.width, 300) + "px";
  const top = box.bottom + 6 + panel.offsetHeight > innerHeight - 8 ? Math.max(8, box.top - panel.offsetHeight - 6) : box.bottom + 6;
  panel.style.top = top + "px";
  panel.style.left = Math.min(Math.max(8, box.left), innerWidth - panel.offsetWidth - 8) + "px";
  shared.menuState = { menu: panel, scrim };
  (searchable ? input : list.querySelector(".dd-option[aria-selected=true]") || list.querySelector(".dd-option"))?.focus();
}

// Phones: the palette is a bottom sheet sized to its content, so a shorter
// result list would move the sheet's top edge and the search box with it.
// While it is open, the sheet keeps the tallest height it has had.
export const phone = matchMedia("(max-width: 760px)");
