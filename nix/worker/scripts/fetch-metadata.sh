# usage: rworker-fetch-metadata DOCUMENT OUTPUT
# Saves a document of the OpenStack metadata service (meta_data.json or
# user_data) to OUTPUT. A worker created without user-data, or with user-data
# that is not a JSON object (cloud-config for the standalone image), gets an
# empty object, so the units that read it only skip their step.
# rworker.metadata=URL on the kernel command line points elsewhere (the boot
# tests' fake metadata service).

metadata_url() {
  local base="" word
  local -a words
  read -r -a words < /proc/cmdline
  for word in "${words[@]}"
  do
    case "$word" in
      rworker.metadata=*)
        base=${word#*=}
        ;;
      # The parameter's name before the module moved to rworker.
      nixbot-worker.metadata=*)
        if [[ -z "$base" ]]
        then
          base=${word#*=}
        fi
        ;;
    esac
  done
  printf '%s\n' "${base:-$RWORKER_METADATA_URL}"
}

main() {
  local document="${1:-}" output="${2:-}" base status
  if [[ -z "$document" || -z "$output" ]]
  then
    echo "usage: $(basename "$0") DOCUMENT OUTPUT" >&2
    return 2
  fi
  base=$(metadata_url)

  umask 077
  status=$(curl -sS --retry 30 --retry-delay 2 --retry-connrefused \
    -o "$output" -w '%{http_code}' "${base}/${document}") || return 1
  case "$status" in
    200)
      ;;
    404)
      if [[ "$document" != user_data ]]
      then
        echo "rworker: the metadata service has no ${document}" >&2
        return 1
      fi
      echo '{}' > "$output"
      return 0
      ;;
    *)
      echo "rworker: the metadata service answered ${status} for ${document}" >&2
      return 1
      ;;
  esac

  if [[ "$document" == user_data ]] \
    && ! jq -e 'type == "object"' "$output" > /dev/null 2>&1
  then
    echo "rworker: the user-data is not a JSON object, ignoring it" >&2
    echo '{}' > "$output"
  fi
}

if [[ "${BASH_SOURCE[0]}" == "${0}" ]]
then
  main "$@"
fi

# vim: set ft=sh et ts=2 sw=2 :
