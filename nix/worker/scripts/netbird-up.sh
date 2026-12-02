# rworker-netbird-up: join NetBird with the one-off setup key the controller
# put into the user-data ({"netbird_setup_key": "...",
# "netbird_management_url": "https://..."}; the URL is optional). The key is
# ephemeral, single use and short-lived, so the copy left in the metadata
# service is worthless once the worker has registered. Without a key (NetBird
# is not configured, or its API failed at creation) the join is skipped.
# NETBIRD is the client wrapper, set by the module.

main() {
  local meta="${RUNTIME_DIRECTORY}/meta_data.json"
  local user_data="${RUNTIME_DIRECTORY}/user-data"
  local key="${RUNTIME_DIRECTORY}/setup-key"
  local name management_url
  local -a args
  rworker-fetch-metadata meta_data.json "$meta" || return 1
  name=$(jq -er '.name' "$meta") || return 1
  rm -f "$meta"
  rworker-fetch-metadata user_data "$user_data" || return 1

  if ! jq -er '.netbird_setup_key // empty' "$user_data" > "$key"
  then
    echo "rworker: no netbird_setup_key in the user-data, skipping NetBird" >&2
    rm -f "$user_data" "$key"
    return 0
  fi
  management_url=$(jq -r '.netbird_management_url // ""' "$user_data")
  rm -f "$user_data"

  args=(up --setup-key-file "$key" --hostname "$name")
  if [[ -n "$management_url" ]]
  then
    args+=(--management-url "$management_url")
  fi
  local status=0
  "$NETBIRD" "${args[@]}" || status=$?
  rm -f "$key"
  if [[ "$status" -eq 0 ]]
  then
    echo "rworker: joined NetBird as ${name}" >&2
  fi
  return "$status"
}

if [[ "${BASH_SOURCE[0]}" == "${0}" ]]
then
  main "$@"
fi

# vim: set ft=sh et ts=2 sw=2 :
