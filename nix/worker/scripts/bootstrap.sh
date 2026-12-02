# rworker-bootstrap: take the worker's identity and login keys from the
# OpenStack metadata service. Runs as a systemd unit with a private
# RUNTIME_DIRECTORY; WORKER_USER and LOG_READER come from the module.

set_name() {
  local meta="$1" name
  name=$(jq -er '.name' "$meta") || return 1
  # The OpenStack name as hostname, for prompts, logs and the overlays.
  # Transient only: the static hostname lives in the read-only /etc.
  hostnamectl hostname --transient "$name" \
    || echo "rworker: could not set the hostname to ${name}" >&2
  printf '%s\n' "$name"
}

write_metadata() {
  local meta="$1"
  # The worker's metadata as of this boot, for anyone on the worker. The
  # enrollment key IDs are left out; the keys themselves are only in the
  # user-data.
  install -d -m 0755 /run/rworker || return 1
  jq --arg system "$(readlink -f /run/current-system)" \
    --arg booted "$(date -u +%FT%TZ)" '{
      source: "initial",
      name, uuid, availability_zone,
      booted: $booted,
      system: $system,
      meta: ((.meta // {}) | del(.setup_key_id, .ts_key_id))
    }' "$meta" > /run/rworker/metadata.json || return 1
  chmod 0644 /run/rworker/metadata.json
}

write_keys() {
  local user_data="$1" keys="/run/ssh-authorized-keys/${WORKER_USER}" collector
  # The creator's keys for the login account. The user-data field keeps its
  # name from when the account was "agent".
  install -d -m 0755 /run/ssh-authorized-keys || return 1
  jq -r '.agent_authorized_keys // [] | .[]' "$user_data" > "$keys" || return 1
  collector=$(jq -r '.log_collector_key // ""' "$user_data") || return 1
  if [[ -n "$collector" ]]
  then
    if [[ -z "$LOG_READER" ]]
    then
      echo "rworker: no log reader in this image, ignoring the collector key" >&2
    elif [[ ! "$collector" =~ ^[A-Za-z0-9+/=]{68}$ ]]
    then
      echo "rworker: invalid collector public key metadata" >&2
      return 1
    else
      printf 'restrict,command="%s" ssh-ed25519 %s rworker-log-collector\n' \
        "$LOG_READER" "$collector" >> "$keys" || return 1
    fi
  fi
  chmod 0644 "$keys"
}

main() {
  local meta="${RUNTIME_DIRECTORY}/meta_data.json"
  local user_data="${RUNTIME_DIRECTORY}/user-data"
  local name status=0
  rworker-fetch-metadata meta_data.json "$meta" || return 1
  name=$(set_name "$meta") || return 1
  write_metadata "$meta" || return 1
  # Progress marker for the console log (and the boot tests).
  echo "rworker: named ${name}, metadata in /run/rworker/metadata.json" >&2
  rworker-fetch-metadata user_data "$user_data" || return 1
  write_keys "$user_data" || status=$?
  rm -f "$meta" "$user_data"
  return "$status"
}

if [[ "${BASH_SOURCE[0]}" == "${0}" ]]
then
  main "$@"
fi

# vim: set ft=sh et ts=2 sw=2 :
