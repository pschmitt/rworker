//! An in-memory compute provider for tests: it answers the handful of
//! OpenStack CLI commands the controller issues and records every call.

use std::cell::RefCell;

use serde_json::{Map, Value, json};

use super::mutations::{Compute, WorkerRecord};

pub(super) struct Server {
    pub id: String,
    pub name: String,
    pub status: String,
    pub properties: Map<String, Value>,
    pub console: String,
}

#[derive(Default)]
struct State {
    servers: Vec<Server>,
    commands: Vec<Vec<String>>,
    created: u32,
    /// Body of the `server create` answer, instead of the new server's id.
    create_response: Option<String>,
    /// Fail every command starting with these arguments.
    failing: Vec<Vec<String>>,
}

/// Serves `server`, `flavor`, `limits`, `image` and `console` commands from a
/// list of servers.
#[derive(Default)]
pub(super) struct FakeCloud(RefCell<State>);

impl FakeCloud {
    pub fn with_server(self, id: &str, name: &str, status: &str, pairs: &[(&str, &str)]) -> Self {
        self.0.borrow_mut().servers.push(Server {
            id: id.into(),
            name: name.into(),
            status: status.into(),
            properties: pairs.iter().map(|(k, v)| ((*k).into(), json!(v))).collect(),
            console: String::new(),
        });
        self
    }

    /// Answer `server create` with this body instead of the new server's id.
    pub fn answering_create_with(self, body: &str) -> Self {
        self.0.borrow_mut().create_response = Some(body.into());
        self
    }

    /// Fail every command that starts with these arguments.
    pub fn failing(self, prefix: &[&str]) -> Self {
        self.0
            .borrow_mut()
            .failing
            .push(prefix.iter().map(|word| (*word).into()).collect());
        self
    }

    /// Names of the servers that exist.
    pub fn names(&self) -> Vec<String> {
        let state = self.0.borrow();
        state.servers.iter().map(|s| s.name.clone()).collect()
    }

    pub fn properties(&self, name: &str) -> Option<Map<String, Value>> {
        let state = self.0.borrow();
        let server = state.servers.iter().find(|s| s.name == name)?;
        Some(server.properties.clone())
    }

    /// How often a command starting with these arguments ran.
    pub fn count(&self, prefix: &[&str]) -> usize {
        self.0
            .borrow()
            .commands
            .iter()
            .filter(|command| {
                command
                    .iter()
                    .map(String::as_str)
                    .take(prefix.len())
                    .eq(prefix.iter().copied())
            })
            .count()
    }

    /// The arguments of the first command that starts with these.
    pub fn first(&self, prefix: &[&str]) -> Option<Vec<String>> {
        self.0
            .borrow()
            .commands
            .iter()
            .find(|command| {
                command
                    .iter()
                    .map(String::as_str)
                    .take(prefix.len())
                    .eq(prefix.iter().copied())
            })
            .cloned()
    }
}

fn answer(value: Value) -> Result<Vec<u8>, String> {
    Ok(value.to_string().into_bytes())
}

impl Compute for FakeCloud {
    type WorkerId = String;

    fn command(&self, args: &[&str]) -> Result<Vec<u8>, String> {
        let mut state = self.0.borrow_mut();
        state
            .commands
            .push(args.iter().map(|arg| (*arg).to_owned()).collect());
        if state
            .failing
            .iter()
            .any(|prefix| args.iter().take(prefix.len()).eq(prefix.iter()))
        {
            return Err(format!("OpenStack {}: failed", args[..2].join(" ")));
        }
        let target = args.last().copied().unwrap_or_default();
        match args {
            ["server", "list", ..] => answer(Value::Array(
                state
                    .servers
                    .iter()
                    .map(|s| json!({"ID": s.id, "Name": s.name, "Properties": s.properties}))
                    .collect(),
            )),
            ["server", "show", ..] => {
                let server = state
                    .servers
                    .iter()
                    .find(|s| s.id == target || s.name == target)
                    .ok_or("OpenStack server show: no such server")?;
                answer(json!({
                    "status": server.status,
                    "properties": server.properties,
                    "OS-EXT-STS:task_state": null,
                    "fault": null,
                    "addresses": {},
                }))
            }
            ["server", "delete", ..] => {
                let before = state.servers.len();
                state.servers.retain(|s| s.id != target && s.name != target);
                if state.servers.len() == before {
                    return Err("OpenStack server delete: no such server".into());
                }
                Ok(Vec::new())
            }
            ["server", "create", ..] => {
                state.created += 1;
                let id = format!("created-{}", state.created);
                let properties = args
                    .windows(2)
                    .filter(|pair| pair[0] == "--property")
                    .filter_map(|pair| pair[1].split_once('='))
                    .map(|(key, value)| (key.to_owned(), json!(value)))
                    .collect();
                state.servers.push(Server {
                    id: id.clone(),
                    name: target.to_owned(),
                    status: "BUILD".into(),
                    properties,
                    console: String::new(),
                });
                match &state.create_response {
                    Some(body) => Ok(body.clone().into_bytes()),
                    None => answer(json!({"id": id})),
                }
            }
            ["console", "log", "show", ..] => {
                let server = state
                    .servers
                    .iter()
                    .find(|s| s.id == target)
                    .ok_or("OpenStack console log show: no such server")?;
                Ok(server.console.clone().into_bytes())
            }
            ["flavor", "show", ..] => answer(json!({"id": "flavor-id", "vcpus": 4, "ram": 8192})),
            ["limits", "show", ..] => answer(json!([
                {"Name": "max_total_cores", "Value": 100},
                {"Name": "total_cores_used", "Value": 4},
                {"Name": "max_total_ram_size", "Value": 1_000_000},
                {"Name": "total_ram_used", "Value": 8192},
                {"Name": "max_total_instances", "Value": 20},
                {"Name": "total_instances_used", "Value": 1},
            ])),
            ["image", "list", ..] => answer(json!([{"ID": "image-id"}])),
            ["image", "show", ..] => answer(json!({
                "name": "worker-image",
                "created_at": "2026-01-01T00:00:00Z",
                "properties": {},
            })),
            _ => Err(format!("fake OpenStack: unexpected command {args:?}")),
        }
    }

    fn worker(&mut self, name: &str) -> Result<Option<WorkerRecord<String>>, String> {
        let state = self.0.borrow();
        Ok(state
            .servers
            .iter()
            .rev()
            .find(|s| s.name == name)
            .map(|s| (s.id.clone(), s.properties.clone())))
    }

    fn set_metadata(
        &mut self,
        worker: &String,
        metadata: Map<String, Value>,
    ) -> Result<(), String> {
        let mut state = self.0.borrow_mut();
        let server = state
            .servers
            .iter_mut()
            .find(|s| &s.id == worker)
            .ok_or("OpenStack server set: no such server")?;
        server.properties.extend(metadata);
        Ok(())
    }

    fn delete_metadata(&mut self, worker: &String, keys: &[&str]) -> Result<(), String> {
        let mut state = self.0.borrow_mut();
        let server = state
            .servers
            .iter_mut()
            .find(|s| &s.id == worker)
            .ok_or("OpenStack server unset: no such server")?;
        for key in keys {
            server.properties.remove(*key);
        }
        Ok(())
    }
}
