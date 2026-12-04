//! `rworker setup nix` (`nix_cache::push`) against a fake worker: what it
//! writes there, in which order, what it reports and what it keeps off the
//! screen. Fake `ssh` and `nix` programs stand in for the worker and this
//! host's Nix; no real worker is involved.

mod common;

use common::{Sandbox, calls};
use serde_json::{Value, json};
use std::process::Stdio;

const NIX_CONFIG: &str = r#"{
  "substituters": {"value": ["https://cache.nixos.org", "s3://cache.example?profile=niks3&region=x"]},
  "extra-substituters": {"value": []},
  "trusted-public-keys": {"value": ["key-1:abc"]},
  "access-tokens": {"value": {"git.example.com": "sekret-token"}}
}"#;

const AWS_CREDENTIALS: &str = "[other]\naws_access_key_id = NOPE\n\n[niks3]\naws_access_key_id = AKIATEST\naws_secret_access_key = topsecret\n";

fn sandbox(label: &str, nix_config: &str) -> Sandbox {
    let sb = Sandbox::new(label);
    sb.write(
        "state/rworker/w-nix1.json",
        r#"{"name":"w-nix1","ip":"10.0.0.9","user":"rworker","kind":"adhoc","host_key":"ssh-ed25519 AAAAC3Nza"}"#,
    );
    sb.write("nix-config.json", nix_config);
    sb.write("aws-credentials", AWS_CREDENTIALS);
    sb.script("nix", "cat \"$FAKE_DIR/nix-config.json\"\n");
    sb.script(
        "ssh",
        r#"for last; do :; done
printf '%s\n' "$last" | head -n 1 >> "$FAKE_LOG"
case "$last" in
"test -d /run/rworker-nix") [ -z "$FAKE_NO_DIR" ] || exit 1 ;;
*"cat > /run/rworker-nix/aws-credentials.new"*) cat > "$FAKE_DIR/pushed-aws" ;;
*"cat > /run/rworker-nix/nix.conf.new"*) cat > "$FAKE_DIR/pushed-conf" ;;
*"nix store info"*)
    [ "${FAKE_STORE_RC:-0}" = 0 ] || { echo "error: access denied" >&2; exit "$FAKE_STORE_RC"; } ;;
*"is-active nix-daemon.socket"*) printf '200\nactive\n' ;;
"systemctl show -p LoadState"*) echo loaded ;;
"systemctl show -p ExecMainStartTimestampMonotonic"*) echo 100 ;;
esac
exit 0
"#,
    );
    sb
}

struct Run {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

fn setup_nix(sb: &Sandbox, args: &[&str], envs: &[(&str, &str)]) -> Run {
    let out = sb
        .rworker()
        .args(["setup", "nix", "w-nix1"])
        .args(args)
        .env("RWORKER_AWS_CREDENTIALS_FILE", sb.path("aws-credentials"))
        .envs(envs.iter().copied())
        .stdin(Stdio::null())
        .output()
        .unwrap();
    Run {
        code: out.status.code(),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    }
}

fn result(run: &Run) -> Value {
    serde_json::from_str(&run.stdout).unwrap_or_else(|_| panic!("{}\n{}", run.stdout, run.stderr))
}

#[test]
fn pushes_the_credentials_first_then_the_nix_conf() {
    let sb = sandbox("push", NIX_CONFIG);
    let run = setup_nix(&sb, &["--json"], &[]);
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    let v = result(&run);
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["daemon"], "restarted");
    assert_eq!(v["reachable"], true);
    assert_eq!(
        (v["cache"].clone(), v["auth"].clone()),
        (json!(true), json!(true))
    );
    assert_eq!(
        v["substituters"],
        json!(["s3://cache.example?profile=niks3&region=x"])
    );
    assert_eq!(v["profiles"], json!(["niks3"]));
    assert_eq!(v["auth_hosts"], json!(["git.example.com"]));

    let conf = sb.read("pushed-conf");
    assert!(
        conf.starts_with("# Pushed by rworker setup nix from "),
        "{conf}"
    );
    assert!(
        conf.contains("\nextra-substituters = s3://cache.example?profile=niks3&region=x\n"),
        "{conf}"
    );
    assert!(
        conf.contains("\nextra-trusted-public-keys = key-1:abc\n"),
        "{conf}"
    );
    assert!(
        conf.contains("\nextra-access-tokens = git.example.com=sekret-token\n"),
        "{conf}"
    );
    // Only the profile the substituter names goes to the worker.
    let aws = sb.read("pushed-aws");
    assert_eq!(
        aws,
        "[niks3]\naws_access_key_id = AKIATEST\naws_secret_access_key = topsecret\n"
    );

    let log = sb.log();
    let position = |needle: &str| {
        log.find(needle)
            .unwrap_or_else(|| panic!("{needle} in\n{log}"))
    };
    assert!(
        position("aws-credentials.new") < position("nix.conf.new"),
        "nix.conf last, it restarts the daemon:\n{log}"
    );
    assert!(
        position("nix.conf.new") < position("nix store info"),
        "{log}"
    );

    // Secrets travel on stdin only.
    for secret in ["sekret-token", "topsecret", "AKIATEST"] {
        assert!(!run.stdout.contains(secret) && !run.stderr.contains(secret));
        assert!(
            !log.contains(secret),
            "{secret} reached an ssh command line"
        );
    }
}

#[test]
fn the_human_summary_says_what_the_worker_can_do_now() {
    let sb = sandbox("human", NIX_CONFIG);
    let run = setup_nix(&sb, &[], &[]);
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    assert!(
        run.stderr
            .contains("substitutes from the S3 cache and fetches private inputs")
            || run
                .stdout
                .contains("substitutes from the S3 cache and fetches private inputs"),
        "{}{}",
        run.stdout,
        run.stderr
    );
}

#[test]
fn a_dry_run_pushes_nothing() {
    let sb = sandbox("dry", NIX_CONFIG);
    let run = setup_nix(&sb, &["--dry-run", "--json"], &[]);
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    let v = result(&run);
    assert_eq!(
        (v["dry_run"].clone(), v["daemon"].clone()),
        (json!(true), json!("dry-run"))
    );
    assert_eq!(v["keys"], json!(["key-1:abc"]));
    assert!(!run.stdout.contains("sekret-token"));
    assert!(
        calls(&sb.log(), "").is_empty(),
        "no ssh at all:\n{}",
        sb.log()
    );
    assert_eq!(sb.read("pushed-conf"), "");
}

#[test]
fn no_cache_pushes_only_the_access_tokens() {
    let sb = sandbox("no-cache", NIX_CONFIG);
    let run = setup_nix(&sb, &["--no-cache", "--json"], &[]);
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    let v = result(&run);
    assert_eq!(
        (v["cache"].clone(), v["auth"].clone()),
        (json!(false), json!(true))
    );
    assert_eq!(v["substituters"], json!([]));
    let conf = sb.read("pushed-conf");
    assert!(
        conf.contains("extra-access-tokens = git.example.com=sekret-token"),
        "{conf}"
    );
    assert!(!conf.contains("substituters"), "{conf}");
    assert_eq!(sb.read("pushed-aws"), "");
    assert!(!sb.log().contains("nix store info"), "{}", sb.log());
}

#[test]
fn auth_hosts_limit_the_tokens() {
    let sb = sandbox("auth-host", NIX_CONFIG);
    let run = setup_nix(
        &sb,
        &["--no-cache", "--auth-host", "other.example.com"],
        &[],
    );
    assert_eq!(run.code, Some(1), "nothing matches");
    assert!(
        run.stderr.contains("no matching access-tokens"),
        "{}",
        run.stderr
    );
    assert!(calls(&sb.log(), "").is_empty(), "{}", sb.log());
}

#[test]
fn nothing_to_push_is_an_error() {
    let sb = sandbox(
        "empty",
        r#"{"substituters": {"value": ["https://cache.nixos.org"]}}"#,
    );
    let run = setup_nix(&sb, &["--json"], &[]);
    assert_eq!(run.code, Some(1));
    assert!(
        run.stderr
            .contains("no s3:// substituter and no access-tokens"),
        "{}",
        run.stderr
    );
    assert!(calls(&sb.log(), "").is_empty(), "{}", sb.log());
}

#[test]
fn a_missing_aws_profile_falls_back_to_the_tokens() {
    let sb = sandbox("no-profile", NIX_CONFIG);
    sb.write("aws-credentials", "[other]\naws_access_key_id = NOPE\n");
    let run = setup_nix(&sb, &["--json"], &[]);
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    assert!(
        run.stderr.contains("No [niks3] profile")
            && run.stderr.contains("pushing the access-tokens only"),
        "{}",
        run.stderr
    );
    let v = result(&run);
    assert_eq!(
        (v["cache"].clone(), v["auth"].clone()),
        (json!(false), json!(true))
    );
    assert_eq!(sb.read("pushed-aws"), "");

    // Without tokens the missing profile is an error.
    let sb = sandbox(
        "no-profile-no-tokens",
        r#"{"substituters": {"value": ["s3://cache.example?profile=niks3"]}}"#,
    );
    sb.write("aws-credentials", "[other]\naws_access_key_id = NOPE\n");
    let run = setup_nix(&sb, &["--json"], &[]);
    assert_eq!(run.code, Some(1));
    assert!(run.stderr.contains("No [niks3] profile"), "{}", run.stderr);
    assert!(calls(&sb.log(), "").is_empty(), "{}", sb.log());
}

#[test]
fn an_old_image_gets_nothing() {
    let sb = sandbox("old", NIX_CONFIG);
    let run = setup_nix(&sb, &["--json"], &[("FAKE_NO_DIR", "1")]);
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    let v = result(&run);
    assert_eq!(
        (v["ok"].clone(), v["daemon"].clone()),
        (json!(false), json!("image-too-old"))
    );
    assert_eq!(sb.read("pushed-conf"), "");

    // The summary says what to do.
    let run = setup_nix(&sb, &[], &[("FAKE_NO_DIR", "1")]);
    assert_eq!(run.code, Some(1));
    assert!(run.stderr.contains("create a new worker"), "{}", run.stderr);
}

#[test]
fn a_cache_the_worker_cannot_reach_is_reported() {
    let sb = sandbox("unreachable", NIX_CONFIG);
    let run = setup_nix(&sb, &["--json"], &[("FAKE_STORE_RC", "1")]);
    assert_eq!(run.code, Some(0), "{}", run.stderr);
    assert!(
        run.stderr
            .contains("The worker cannot reach the S3 cache: error: access denied"),
        "{}",
        run.stderr
    );
    let v = result(&run);
    assert_eq!(
        (v["ok"].clone(), v["reachable"].clone()),
        (json!(false), json!(false))
    );
    assert_eq!(v["daemon"], "restarted");
}
