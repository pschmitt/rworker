import { shared, state } from "./state.js";
import { $, closeMenu, el, fail, icon, toast } from "./dom.js";
import { ciProviders, duration, filterTests, isPool, profileSpecs, ttlSeconds, whenLabel } from "./format.js";
import { profileTile, select, sourceWorker } from "./views.js";
import { loadDetailJobs, updateDetail } from "./detail.js";
import { openTerminal } from "./term.js";
import { refresh, request } from "./net.js";

// Action forms
const formTitles = {
  create: ["New worker", "Create worker"], extend: ["Extend lease", "Extend"],
  topic: ["Edit topic", "Save topic"], claim: ["Claim worker", "Claim worker"],
  delete: ["Delete worker", "Delete worker"], start: ["Start job", "Start job"],
  register: ["Register log file", "Register log"], "renew-token": ["Renew cache token", "Renew token"],
};

const lifetimes = ["30m", "1h", "2h", "4h", "8h", "24h"];

function field(label, name, { value = "", kind = "input", required = true, help, placeholder, attrs = {} } = {}) {
  const wrap = el("div", "field");
  const input = el(kind);
  input.id = "field-" + name;
  input.name = name;
  input.value = value;
  if (placeholder) input.placeholder = placeholder;
  input.required = required;
  for (const [key, attr] of Object.entries(attrs)) input.setAttribute(key, attr);
  const caption = el("label", null, label);
  caption.htmlFor = input.id;
  wrap.append(caption, input);
  if (help) wrap.append(el("small", null, help));
  return wrap;
}

function expiryPreview(wrap, worker) {
  const preview = el("p", "expiry-preview");
  const update = () => {
    const checked = wrap.querySelector('input[name="ttl"]:checked')?.value;
    const value = checked === "custom" ? wrap.querySelector('[name="ttl_custom"]').value.trim() : checked;
    const seconds = ttlSeconds(value);
    const now = Date.now() / 1000;
    preview.classList.remove("capped");
    if (seconds == null) {
      preview.replaceChildren(icon("clock"), el("span", "muted", "Enter a lifetime such as 90m, 2h or 1h30m."));
      return;
    }
    let expiry = now + seconds;
    let note = "in " + duration(seconds);
    if (worker?.max_lifetime_end > 0 && expiry > worker.max_lifetime_end) {
      expiry = worker.max_lifetime_end;
      note = "capped at its maximum lifetime";
      preview.classList.add("capped");
    }
    const parts = [icon(preview.classList.contains("capped") ? "alert" : "clock"), el("span", null, "New expiry: ", el("strong", null, whenLabel(expiry)), " · " + note)];
    if (worker?.expires_at > 0) parts.push(el("span", "muted", " (now " + (worker.expires_at > now ? whenLabel(worker.expires_at) : "overdue") + ")"));
    preview.replaceChildren(...parts);
  };
  wrap.addEventListener("change", update);
  wrap.addEventListener("input", update);
  update();
  return preview;
}

function lifetimeField(initial = "2h", help, worker) {
  const wrap = el("fieldset", "field");
  wrap.append(el("legend", null, "Lifetime"));
  const segs = el("div", "segs");
  const custom = el("input");
  custom.name = "ttl_custom";
  custom.id = "field-ttl-custom";
  custom.placeholder = "e.g. 90m or 12h";
  custom.setAttribute("aria-label", "Custom lifetime");
  const preset = lifetimes.includes(initial);
  for (const value of [...lifetimes, "custom"]) {
    const input = el("input");
    input.type = "radio";
    input.name = "ttl";
    input.value = value;
    input.checked = preset ? value === initial : value === "custom";
    input.addEventListener("change", () => { custom.hidden = value !== "custom"; if (value === "custom") custom.focus(); });
    segs.append(el("label", "seg", input, el("span", null, value === "custom" ? "Custom" : value)));
  }
  custom.hidden = preset;
  if (!preset) custom.value = initial;
  wrap.append(segs, custom, expiryPreview(wrap, worker));
  if (help) wrap.append(el("small", null, help));
  return wrap;
}

function toggleField(title, name, detail, checked = false, ic) {
  const input = el("input");
  input.type = "checkbox";
  input.name = name;
  input.checked = checked;
  const label = el("label", "switch");
  if (ic) label.append(icon(ic));
  label.append(el("span", null, el("strong", null, title), detail ? el("small", null, detail) : null), input);
  return label;
}

let formTicket = 0;

export async function form(action, worker, options = {}) {
  if (!state.authenticated) return;
  closeMenu();
  // Another form() call may start while the profiles load; the latest wins.
  const ticket = ++formTicket;
  shared.currentAction = { action, ...(worker ? { worker: worker.name } : {}) };
  const dialog = $("dialog");
  const [title, submit] = formTitles[action];
  dialog.classList.toggle("drawer", action === "create");
  $("dialog-title").textContent = title;
  $("dialog-note").textContent = worker ? worker.name : "";
  $("dialog-note").className = "dialog-note" + (worker ? " mono" : "");
  $("dialog-hint").textContent = "";
  $("confirm").replaceChildren(submit);
  $("confirm").className = "btn " + (action === "delete" ? "danger" : "primary");
  $("form-error").hidden = true;
  const fields = $("form-fields");
  fields.replaceChildren();
  if (action === "create") {
    let profiles = state.rows.profiles;
    let profilesFailed = false;
    if (!profiles) {
      try { profiles = await request("profiles"); state.rows.profiles = profiles; } catch { profiles = []; profilesFailed = true; }
    }
    if (!state.authenticated || ticket !== formTicket) return;
    const live = (state.rows.workers || []).filter((row) => !row.retired && !isPool(row)).length;
    $("dialog-note").textContent = live ? `${live} ad-hoc worker${live === 1 ? "" : "s"} running` : "";
    const initial = options.profile || profiles.find((item) => item.default)?.name || profiles[0]?.name || "standard";
    const picker = el("fieldset", "field");
    picker.append(el("legend", null, "Profile"));
    const list = el("div", "picker");
    if (profiles.length) {
      for (const profile of profiles) {
        const input = el("input");
        input.type = "radio";
        input.name = "profile";
        input.value = profile.name;
        input.checked = profile.name === initial;
        const sub = [ciProviders[profile.provider], ...profileSpecs(profile)].filter(Boolean).join(" · ");
        list.append(el("label", "pick", input, profileTile(profile),
          el("span", null, el("strong", null, profile.name), profile.default ? el("span", "tag default", "default") : null, el("small", null, sub || profile.flavor || "")),
          profile.arch ? el("span", "tag", profile.arch) : el("span")));
      }
    } else {
      if (profilesFailed) list.append(el("p", "muted", "The profile list could not be loaded. Enter the profile name instead."));
      list.append(field("Profile name", "profile", { value: initial }));
    }
    picker.append(list);
    fields.append(picker, lifetimeField(options.ttl || "2h", "Workers still in use when their lease ends get up to an hour of grace."),
      field("Topic", "topic", { value: options.topic || "", required: false, placeholder: "What is this worker for?", attrs: { maxlength: "255" } }),
      field("Additional SSH public keys", "ssh_key", { value: options.ssh_key || "", kind: "textarea", required: false, placeholder: "ssh-ed25519 AAAA…", help: "One public key per line." }),
      toggleField("Open SSH when ready", "open_ssh", "The terminal opens once the host key is pinned.", true, "terminal"));
    // NetBird groups and Tailscale tags the selected profile lets clients add.
    const overlays = el("fieldset", "field");
    fields.append(overlays);
    const advanced = el("details", "advanced");
    const overrides = el("div", "grid2",
      field("Flavor override", "flavor", { required: false }),
      field("Disk override (GiB)", "disk", { required: false, attrs: { type: "number", min: "1", max: "4294967295", step: "1" } }),
      field("Agent ID", "agent_id", { required: false, attrs: { maxlength: "128", pattern: "[A-Za-z0-9._:][A-Za-z0-9._:\\-]*" } }));
    advanced.append(el("summary", null, "Advanced: flavor, disk, agent ID, scratch, cache token"), overrides,
      el("div", "list", toggleField("Scratch worker", "scratch", "Lives up to 7 days instead of 24 hours."),
        toggleField("Skip the niks3 push token", "no_niks3_token", null)));
    fields.append(advanced);
    const updateProvider = () => {
      const name = fields.querySelector('input[name="profile"]:checked')?.value || fields.querySelector('[name="profile"]')?.value;
      const profile = profiles.find((row) => row.name === name);
      const ci = Object.hasOwn(ciProviders, profile?.provider) || /^(gh-(aarch64|x86_64)|gl-x86_64(-lease)?)$/.test(name || "");
      advanced.hidden = ci;
      for (const node of advanced.querySelectorAll("input")) node.disabled = ci;
      fields.querySelector("#field-flavor").placeholder = profile?.flavor || "Profile default";
      fields.querySelector("#field-disk").placeholder = profile?.disk ? String(profile.disk) : "Profile default";
      const offered = [
        ["netbird_groups", "NetBird group", profile?.netbird_allowed_groups],
        ["tailscale_tags", "Tailscale tag", profile?.tailscale_allowed_tags],
      ].flatMap(([key, kind, values]) => (ci ? [] : values || []).map((value) => [key, kind, value]));
      const toggles = el("div", "list");
      for (const [key, kind, value] of offered) {
        const toggle = toggleField(value, key, kind);
        toggle.querySelector("input").value = value;
        toggles.append(toggle);
      }
      overlays.replaceChildren(el("legend", null, "Network access"), toggles);
      overlays.hidden = !offered.length;
    };
    list.addEventListener("change", updateProvider);
    updateProvider();
    $("dialog-hint").textContent = "Ready in 1 to 4 minutes";
  }
  if (action === "extend") {
    fields.append(lifetimeField(options.ttl || "2h", "The expiry is set to now plus this duration.", sourceWorker(worker.name) || worker));
  }
  if (["topic", "claim"].includes(action)) {
    fields.append(field("Topic", "topic", { value: worker?.topic || "", required: action === "claim", placeholder: "What is this worker for?", attrs: { maxlength: "255" } }));
    if (action === "claim") fields.prepend(el("p", "confirm-text muted", "Take over this worker: it is recorded as yours, with this topic."));
  }
  if (action === "start") {
    fields.append(field("Job name", "job", { placeholder: "e.g. cargo-test", attrs: jobNameAttrs }),
      field("Topic", "topic", { required: false, placeholder: "What is this job for?", attrs: { maxlength: "255" } }),
      field("Command", "command", { kind: "textarea", placeholder: "cd repo && nix develop -c cargo test", help: "Runs on the worker from the home directory. Output appears under Logs." }));
  }
  if (action === "register") {
    fields.append(field("Job name", "job", { attrs: jobNameAttrs }),
      field("Topic", "topic", { required: false, placeholder: "What is this job for?", attrs: { maxlength: "255" } }),
      field("Absolute log path on the worker", "path", { placeholder: "/home/rworker/build.log" }));
  }
  if (action === "delete") {
    const running = state.selected?.name === worker.name ? (state.detailJobs || []).filter((job) => filterTests.jobs.active(job)) : [];
    fields.append(el("p", "confirm-text", "Delete ", el("span", "mono", worker.name), " and release its compute? Everything on the worker is lost."));
    if (running.length) fields.append(el("div", "warn-box", icon("alert"), el("span", null, `${running.length} job${running.length === 1 ? " is" : "s are"} still running: ${running.map((job) => job.job).join(", ")}.`)));
  }
  if (action === "renew-token") fields.append(el("p", "confirm-text", "Issue a new niks3 cache token for ", el("span", "mono", worker.name), "?"));
  dialog.showModal();
  const first = fields.querySelector("input:not([type=radio]):not([type=checkbox]), textarea") ;
  if (action !== "create" && first) first.focus();
  else if (action === "delete") $("dismiss").focus();
}

function collectForm(target) {
  const entries = new FormData(target);
  const data = Object.fromEntries(entries);
  const action = { ...shared.currentAction };
  for (const [key, value] of Object.entries(data)) if (key !== "ttl_custom") action[key] = typeof value === "string" ? value.trim() : value;
  // Checkbox lists: every checked value, not only the last.
  for (const key of ["netbird_groups", "tailscale_tags"]) if (entries.has(key)) action[key] = entries.getAll(key);
  if (data.ttl === "custom") action.ttl = String(data.ttl_custom || "").trim();
  return action;
}

const jobNameAttrs = { maxlength: "128", pattern: "[A-Za-z0-9][A-Za-z0-9._\\-]*", title: "Letters, digits, dots, underscores and dashes; start with a letter or digit." };

export async function runAction(action, message) {
  try {
    await request("action", action);
    toast(message);
    shared.lastHeadKey = "";
    await refresh(true);
    if (state.selected && !shared.logSocket && action.action !== "delete") updateDetail();
    if (state.selected) loadDetailJobs(state.selected);
    return true;
  } catch (error) {
    fail(error.message);
    return false;
  }
}

// Creating a worker takes minutes, so the controller runs it in the
// background: the create request returns an id at once and the console
// follows /v1/ui/creates. Creates still running after a reload are listed
// there and followed again.
export const creates = new Map();

const createsSeenKey = "rworker.creates.seen";

function seenCreates() {
  try { return new Set(JSON.parse(localStorage.getItem(createsSeenKey) || "[]")); } catch { return new Set(); }
}

function markCreateSeen(id) {
  const seen = seenCreates();
  seen.add(id);
  try { localStorage.setItem(createsSeenKey, JSON.stringify([...seen].slice(-64))); } catch { /* Storage disabled. */ }
}

function createLabel(record) {
  return `${record.profile} \u00b7 ${record.ttl}${record.topic ? " \u00b7 " + record.topic : ""}`;
}

function showCreate(record, openSsh = false) {
  let tracked = creates.get(record.id);
  if (!tracked) {
    tracked = { record, toast: null, ssh: openSsh };
    creates.set(record.id, tracked);
  }
  tracked.record = record;
  if (record.state === "running") {
    const seconds = Math.max(0, Math.floor(Date.now() / 1000 - record.started_at));
    const text = "Creating a worker\u2026";
    const opts = { tone: "busy", detail: `${createLabel(record)} \u00b7 ${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, "0")}` };
    if (tracked.toast) tracked.toast.update(text, opts);
    else tracked.toast = toast(text, opts);
    return;
  }
  tracked.toast?.close();
  creates.delete(record.id);
  markCreateSeen(record.id);
  if (record.state === "done") {
    const name = record.worker;
    toast(name ? `${name} is ready.` : "Worker is ready.", {
      timeout: 12000,
      actions: name ? [{ label: "Open", run: () => select({ name }) }, { label: "SSH", run: () => openTerminal({ name }) }] : [],
    });
    if (tracked.ssh && name) openTerminal({ name });
  } else {
    toast("Could not create the worker.", {
      tone: "error",
      detail: record.error || createLabel(record),
      actions: [{ label: "Try again", run: () => form("create", null, { profile: record.profile, ttl: record.ttl, topic: record.topic }) }],
    });
  }
  refresh(true);
}

// Polls while a create runs; the first call after sign-in also picks up
// creates that finished while the console was closed.
export function followCreates(first = false) {
  clearTimeout(shared.createPoll);
  shared.createPoll = setTimeout(async () => {
    if (!state.authenticated) return;
    let rows;
    try { rows = await request("creates"); } catch { rows = null; }
    if (!state.authenticated) return;
    if (Array.isArray(rows)) {
      const seen = seenCreates();
      const now = Date.now() / 1000;
      for (const record of rows) {
        if (record.state === "running" || creates.has(record.id)) showCreate(record);
        else if (first && !seen.has(record.id) && now - (record.finished_at || 0) < 900) showCreate(record);
      }
      // Only the console that submitted a create sees it vanish from the list
      // when the controller restarts; report it instead of waiting forever.
      for (const [id, tracked] of creates) {
        if (!rows.some((record) => record.id === id)) {
          tracked.toast?.close();
          creates.delete(id);
          toast("Lost track of a worker being created.", { tone: "error", detail: createLabel(tracked.record) + ". Check the workers list.", actions: [{ label: "Workers", run: () => { location.hash = "workers"; refresh(true); } }] });
        }
      }
    }
    if (creates.size) followCreates();
  }, first ? 0 : 2000);
}

async function createWorker(action) {
  const openSsh = action.open_ssh === "on";
  delete action.open_ssh;
  for (const key of ["flavor", "disk", "agent_id", "ssh_key"]) if (!action[key]) delete action[key];
  if (action.disk) action.disk = Number(action.disk);
  for (const key of ["scratch", "no_niks3_token"]) action[key] = action[key] === "on";
  try {
    const result = await request("action", action);
    if (result?.create) {
      showCreate(result.create, openSsh);
      followCreates();
    }
  } catch (error) {
    toast("Could not create the worker.", {
      tone: "error",
      detail: error.message,
      // A refused or invalid request created nothing, so retrying is safe.
      // Anything else (a dropped connection, a gateway error) may have
      // started one: the list of creates settles that.
      actions: error.status >= 400 && error.status < 500 ? [{ label: "Try again", run: () => form("create", null, action) }] : [{ label: "Workers", run: () => { location.hash = "workers"; refresh(true); } }],
    });
    followCreates(true);
  }
}

const actionMessages = {
  extend: (a) => `${a.worker} now expires in ${a.ttl}.`,
  topic: () => "Topic saved.",
  claim: (a) => `You now own ${a.worker}.`,
  start: (a) => `Started ${a.job}.`,
  register: (a) => `Registered ${a.job}.`,
  "renew-token": () => "Cache token renewed.",
  delete: (a) => `Deleted ${a.worker}.`,
};

$("action-form").addEventListener("submit", async (event) => {
  event.preventDefault();
  const action = collectForm(event.target);
  const missing = [...event.target.querySelectorAll("[required]")].find((node) => !node.disabled && !node.closest("[hidden]") && !node.value.trim());
  const problem = missing ? `Fill in ${missing.labels?.[0]?.textContent || missing.name}.` :
    ["create", "extend"].includes(action.action) && !/^\d[\dhm]{0,15}$/.test(action.ttl || "") ? "Enter a lifetime such as 90m, 2h or 1h30m." :
    action.action === "create" && action.ssh_key && action.ssh_key.split(/\r?\n/).some((line) => line.trim() && !/^(ssh-ed25519|ssh-mldsa44-ed25519|ssh-rsa) [A-Za-z0-9+/]+={0,2}(?:[ \t]+[^\r\n]*)?$/.test(line.trim())) ? "Enter a valid Ed25519, ML-DSA-44+Ed25519 or RSA SSH public key." : "";
  if (problem) {
    $("form-error").textContent = problem;
    $("form-error").hidden = false;
    (missing || (action.ssh_key && problem.includes("SSH public key") ? $("field-ssh_key") : $("field-ttl-custom")))?.focus();
    return;
  }
  if (action.action === "create") {
    $("dialog").close();
    createWorker(action);
    return;
  }
  $("confirm").disabled = true;
  $("confirm").prepend(icon("loader", "spin"));
  $("form-error").hidden = true;
  try {
    await request("action", action);
    $("dialog").close();
    toast(actionMessages[action.action](action));
    if (action.action === "delete") location.hash = "workers";
    shared.lastHeadKey = "";
    await refresh(true);
    if (state.selected && action.action !== "delete") {
      loadDetailJobs(state.selected);
      if (action.action === "start") { state.tab = "logs"; select(state.selected, action.job); }
      else if (!shared.logSocket) updateDetail();
    }
  } catch (error) {
    $("form-error").textContent = error.message;
    $("form-error").hidden = false;
  } finally {
    $("confirm").disabled = false;
    $("confirm").querySelector(".spin")?.remove();
  }
});

$("action-form").addEventListener("keydown", (event) => {
  if (event.key === "Enter" && (event.ctrlKey || event.metaKey)) {
    event.preventDefault();
    $("action-form").requestSubmit();
  }
});
