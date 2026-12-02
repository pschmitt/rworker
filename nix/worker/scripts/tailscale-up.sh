# rworker-tailscale-up: join Tailscale with the auth key the controller put
# into the user-data ({"tailscale_auth_key": "tskey-auth-..."}): ephemeral,
# single use, short-lived and tagged, so the copy left in the metadata
# service is worthless once the worker has registered, and the node leaves
# the tailnet by itself. A missing key or a failed join is only logged: the
# other overlay may still work. TAILSCALE is the CLI, set by the module; the
# arguments are extra `tailscale up` flags.

main() {
  local meta="${RUNTIME_DIRECTORY}/meta_data.json"
  local user_data="${RUNTIME_DIRECTORY}/user-data"
  local key="${RUNTIME_DIRECTORY}/auth-key"
  local name
  rworker-fetch-metadata meta_data.json "$meta" || return 1
  name=$(jq -er '.name' "$meta") || return 1
  rm -f "$meta"
  rworker-fetch-metadata user_data "$user_data" || return 1

  if ! jq -er '.tailscale_auth_key // empty' "$user_data" > "$key"
  then
    echo "rworker: no tailscale_auth_key in the user-data, skipping Tailscale" >&2
    rm -f "$user_data" "$key"
    return 0
  fi
  rm -f "$user_data"

  if timeout 150 "$TAILSCALE" up \
    --auth-key "file:${key}" \
    --hostname "$name" \
    --accept-dns=false \
    --accept-routes=false \
    --ssh=false "$@"
  then
    echo "rworker: joined Tailscale as ${name}" >&2
  else
    echo "rworker: Tailscale join failed, NetBird may still work" >&2
  fi
  rm -f "$key"
}

if [[ "${BASH_SOURCE[0]}" == "${0}" ]]
then
  main "$@"
fi

# vim: set ft=sh et ts=2 sw=2 :
