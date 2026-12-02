//! Which NetBird groups and Tailscale tags a new worker joins.
//!
//! Groups and tags decide what a worker can reach under the overlays'
//! access policies, so a client may only add those its profile allows.

use serde_json::Value;

#[derive(Debug, Default, PartialEq)]
pub(super) struct Overlay {
    /// NetBird groups (names) of the setup key.
    pub netbird_groups: Vec<String>,
    /// Tailscale tags of the auth key, next to the configured `tailscale.tag`.
    pub tailscale_tags: Vec<String>,
    /// A group was asked for: the worker must join NetBird.
    pub require_netbird: bool,
    /// A tag was asked for: the worker must join Tailscale.
    pub require_tailscale: bool,
    /// The profile joins no overlay (`"overlays": false`): the controller
    /// reaches its workers on their fixed address.
    pub disabled: bool,
}

impl Overlay {
    /// One NetBird group and the configured Tailscale tag (pool workers).
    pub fn group(group: &str) -> Self {
        let mut overlay = Self::default();
        push(&mut overlay.netbird_groups, group);
        overlay
    }

    /// An ad-hoc worker of `profile`: the `base` group, the profile's
    /// `netbird.groups` and `tailscale.tags`, and the requested groups and
    /// tags the profile lists in `netbird.allowedGroups` and
    /// `tailscale.allowedTags`.
    pub fn for_profile(
        cfg: &Value,
        profile: &str,
        base: &str,
        groups: &[&str],
        tags: &[&str],
    ) -> Result<Self, String> {
        let options = &cfg["profiles"][profile];
        if options["overlays"].as_bool() == Some(false) {
            if !super::worker_ssh::fixed_addresses(cfg) {
                return Err(format!(
                    "profile {profile} joins no overlay, but fixedAddress is not set"
                ));
            }
            if !groups.is_empty() || !tags.is_empty() {
                return Err(format!("profile {profile} joins no overlay"));
            }
            return Ok(Self {
                disabled: true,
                ..Self::default()
            });
        }
        let mut overlay = Self::group(base);
        for group in strings(&options["netbird"]["groups"], "netbird.groups", profile)? {
            push(&mut overlay.netbird_groups, &group);
        }
        for tag in strings(&options["tailscale"]["tags"], "tailscale.tags", profile)? {
            valid_tag(&tag)?;
            push(&mut overlay.tailscale_tags, &tag);
        }
        let allowed_groups = strings(
            &options["netbird"]["allowedGroups"],
            "netbird.allowedGroups",
            profile,
        )?;
        for group in groups {
            if !overlay.netbird_groups.iter().any(|known| known == group)
                && !allowed_groups.iter().any(|allowed| allowed == group)
            {
                return Err(format!(
                    "NetBird group {group:?} is not allowed for profile {profile}"
                ));
            }
            push(&mut overlay.netbird_groups, group);
        }
        let allowed_tags = strings(
            &options["tailscale"]["allowedTags"],
            "tailscale.allowedTags",
            profile,
        )?;
        for tag in tags {
            valid_tag(tag)?;
            if !overlay.tailscale_tags.iter().any(|known| known == tag)
                && cfg["tailscale"]["tag"].as_str() != Some(tag)
                && !allowed_tags.iter().any(|allowed| allowed == tag)
            {
                return Err(format!(
                    "Tailscale tag {tag:?} is not allowed for profile {profile}"
                ));
            }
            push(&mut overlay.tailscale_tags, tag);
        }
        overlay.require_netbird = !groups.is_empty();
        overlay.require_tailscale = !tags.is_empty();
        if overlay.require_netbird && cfg["netbirdApi"].as_str().is_none_or(str::is_empty) {
            return Err("--netbird-group: NetBird is not configured".into());
        }
        if overlay.require_tailscale && !cfg["tailscale"].is_object() {
            return Err("--tailscale-tag: Tailscale is not configured".into());
        }
        Ok(overlay)
    }
}

fn push(list: &mut Vec<String>, value: &str) {
    if !value.is_empty() && !list.iter().any(|known| known == value) {
        list.push(value.to_owned());
    }
}

fn strings(value: &Value, key: &str, profile: &str) -> Result<Vec<String>, String> {
    match value {
        Value::Null => Ok(Vec::new()),
        Value::Array(items) => items
            .iter()
            .map(|item| {
                item.as_str()
                    .filter(|item| !item.is_empty())
                    .map(str::to_owned)
                    .ok_or_else(|| format!("profile {profile}: {key} must list strings"))
            })
            .collect(),
        _ => Err(format!("profile {profile}: {key} must be a list")),
    }
}

/// `tag:NAME`, as Tailscale accepts it.
fn valid_tag(tag: &str) -> Result<(), String> {
    let name = tag.strip_prefix("tag:").unwrap_or_default();
    if name.is_empty()
        || !name.starts_with(|c: char| c.is_ascii_alphabetic())
        || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
    {
        return Err(format!("invalid Tailscale tag {tag:?} (expected tag:NAME)"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn config() -> Value {
        json!({
            "netbirdApi": "https://netbird.example.invalid",
            "tailscale": {"tag": "tag:rworker"},
            "profiles": {
                "standard": {
                    "netbird": {"groups": ["builders"], "allowedGroups": ["staging"]},
                    "tailscale": {"tags": ["tag:build"], "allowedTags": ["tag:staging"]},
                },
                "plain": {"flavor": "small"},
            },
        })
    }

    #[test]
    fn profile_groups_and_tags_join_the_base_group() {
        let overlay = Overlay::for_profile(&config(), "standard", "workers", &[], &[]).unwrap();
        assert_eq!(overlay.netbird_groups, ["workers", "builders"]);
        assert_eq!(overlay.tailscale_tags, ["tag:build"]);
        assert!(!overlay.require_netbird && !overlay.require_tailscale);
        let plain = Overlay::for_profile(&config(), "plain", "workers", &[], &[]).unwrap();
        assert_eq!(plain, Overlay::group("workers"));
    }

    #[test]
    fn requested_groups_and_tags_must_be_allowed() {
        let overlay = Overlay::for_profile(
            &config(),
            "standard",
            "workers",
            &["staging", "builders"],
            &["tag:staging", "tag:rworker"],
        )
        .unwrap();
        assert_eq!(overlay.netbird_groups, ["workers", "builders", "staging"]);
        assert_eq!(
            overlay.tailscale_tags,
            ["tag:build", "tag:staging", "tag:rworker"]
        );
        assert!(overlay.require_netbird && overlay.require_tailscale);

        let error = Overlay::for_profile(&config(), "standard", "workers", &["admins"], &[]);
        assert_eq!(
            error.unwrap_err(),
            "NetBird group \"admins\" is not allowed for profile standard"
        );
        let error = Overlay::for_profile(&config(), "plain", "workers", &[], &["tag:staging"]);
        assert!(error.unwrap_err().contains("not allowed for profile plain"));
    }

    #[test]
    fn a_profile_can_join_no_overlay_with_fixed_addresses() {
        let mut cfg = config();
        cfg["profiles"]["private"] = json!({"overlays": false});
        let error = Overlay::for_profile(&cfg, "private", "workers", &[], &[]).unwrap_err();
        assert!(error.contains("fixedAddress is not set"));
        cfg["fixedAddress"] = json!(true);
        let overlay = Overlay::for_profile(&cfg, "private", "workers", &[], &[]).unwrap();
        assert!(overlay.disabled && overlay.netbird_groups.is_empty());
        let error = Overlay::for_profile(&cfg, "private", "workers", &["staging"], &[]);
        assert_eq!(error.unwrap_err(), "profile private joins no overlay");
    }

    #[test]
    fn tags_are_validated_and_overlays_must_be_configured() {
        for tag in ["staging", "tag:", "tag:9x", "tag:a_b"] {
            assert!(valid_tag(tag).is_err(), "{tag}");
        }
        assert!(valid_tag("tag:ci-x86").is_ok());
        let cfg = json!({"profiles": {"standard": {"netbird": {"allowedGroups": ["x"]}}}});
        let error = Overlay::for_profile(&cfg, "standard", "", &["x"], &[]).unwrap_err();
        assert!(error.contains("NetBird is not configured"));
        let cfg = json!({"profiles": {"standard": {"netbird": {"groups": "x"}}}});
        let error = Overlay::for_profile(&cfg, "standard", "", &[], &[]).unwrap_err();
        assert_eq!(error, "profile standard: netbird.groups must be a list");
    }
}
