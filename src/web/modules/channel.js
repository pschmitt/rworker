// The console's one event channel (/v1/ui/updates), without the socket: what
// its messages mean and when it reconnects. Pure, so tests can import it.
//
// Every message is a JSON object with a type:
//   inventory  the worker list changed: fetch it again (If-None-Match)
//   jobs       jobs changed
//   events     there are new events
//   creates    a worker creation started or ended
//   heartbeat  nothing changed; the server sends one every 5 s
// A message carries no data, only the news that a view is out of date, so a
// missed message costs nothing the next fetch does not catch up.

// Browsers cannot see ping frames, so a channel that has delivered nothing
// (heartbeats included) for this long is treated as dead.
export const silenceMs = 60000;
export const firstBackoffMs = 2000;
export const maxBackoffMs = 30000;

const known = new Set(["inventory", "jobs", "events", "creates", "heartbeat"]);

// The type of a message, or null for anything the console does not know
// (a newer server may send more).
export function parseMessage(data) {
  if (typeof data !== "string") return null;
  try {
    const type = JSON.parse(data)?.type;
    return known.has(type) ? type : null;
  } catch {
    return null;
  }
}

// What to fetch again for a message while VIEW is open. Only the Workers and
// Jobs views show the inventory, so no other view fetches it; any change of
// jobs, workers or creates can carry events, which the toasts follow.
export function actionsFor(type, view) {
  switch (type) {
    case "inventory": return view === "workers" || view === "jobs" ? ["workers", "events"] : ["events"];
    case "jobs": return ["jobs", "events"];
    case "events": return ["events"];
    case "creates": return ["creates"];
    default: return [];
  }
}

// After (re)connecting nothing is known about what happened meanwhile:
// fetch everything the channel keeps current.
export function resyncActions(view) {
  return [...new Set([...actionsFor("inventory", view), "jobs", "events", "creates"])];
}

// The reconnect delay after DELAY: doubled up to a limit.
export function nextBackoff(delay) {
  return Math.min(delay * 2, maxBackoffMs);
}

// Whether a channel last heard from at SEEN (ms) is silent at NOW (ms).
export function isSilent(now, seen) {
  return now - seen > silenceMs;
}
