# Overlay networks

The controller reaches OpenStack workers over NetBird, Tailscale or both.
It never uses a floating IP for this. For each new worker it mints a
one-time, ephemeral registration key per configured overlay and puts the
keys into the server's user-data. The worker joins with them at boot (see
[Join the rworker controller](images.md#join-the-rworker-controller)).

Each overlay is optional. A worker is created when at least one overlay can
enroll it. The client and the controller then use whichever address answers
SSH, NetBird first. After the worker has booted, the controller deletes the
keys that were not used. The providers remove the ephemeral peers once the
worker is gone, and `down` and the reaper also delete them right away.

CI leases use the same provider settings but join on demand. See
[Mesh access from CI workers](ci-mesh.md).

## NetBird

| Setting | Meaning |
| --- | --- |
| `netbirdApi` | Management API URL, for example `https://netbird.example.com/api`. Without it NetBird is off. |
| `netbirdTokenFile` | File with a personal access token of a service user that can create setup keys and read and delete peers. |
| `netbirdAdhocGroup` | Group that ad-hoc workers join. It must already exist. |
| `netbirdManagementUrl` | Management URL the workers join, for a self-hosted NetBird. Leave it unset for NetBird Cloud. |

Setup keys are one-off, ephemeral, expire after a day and add the peer to
the group. The NetBird access policies of that group decide what workers
can reach and who can reach them. The controller needs SSH access to the
group's peers.

## Tailscale

```json
{
  "tailscale": {
    "oauthFile": "/run/secrets/rworker-tailscale-oauth.json",
    "tag": "tag:rworker"
  }
}
```

`oauthFile` holds `{"client_id": "...", "client_secret": "..."}` of an
OAuth client with the `auth_keys` and `devices:core` scopes that owns `tag`.
`api` overrides the API base URL. Auth keys are single use, ephemeral,
preauthorized, expire after a day and carry `tag`. The controller lists and
deletes only devices with that tag. Your tailnet policy decides what the
tag can reach.
