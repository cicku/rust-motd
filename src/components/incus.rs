use async_trait::async_trait;
use hyper::{body, Client};
use hyperlocal::{UnixClientExt, Uri};
use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use serde::Deserialize;
use std::time::Duration;
use termion::{color, style};
use thiserror::Error;

use crate::component::Component;
use crate::config::global_config::GlobalConfig;
use crate::constants::INDENT_WIDTH;
use crate::default_prepare;

const DEFAULT_TITLE: &str = "Incus";
const DEFAULT_SOCKET: &str = "unix:///var/lib/incus/unix.socket";
const DEFAULT_TIMEOUT: u64 = 5;

#[derive(knus::Decode, Debug)]
pub struct IncusInstance {
    #[knus(property)]
    pub name: String,
    #[knus(property)]
    pub display_name: Option<String>,
}

#[derive(knus::Decode, Debug)]
pub struct Incus {
    #[knus(children(name = "instance"))]
    pub instances: Vec<IncusInstance>,

    #[knus(property, default=DEFAULT_TITLE.into())]
    pub title: String,

    #[knus(property, default=DEFAULT_SOCKET.into())]
    pub socket: String,

    #[knus(property)]
    pub project: Option<String>,

    #[knus(property, default=DEFAULT_TIMEOUT)]
    pub timeout: u64,
}

#[derive(Error, Debug)]
pub enum IncusError {
    #[error("Could not connect to {socket:?}: {source}")]
    Connect {
        socket: String,
        source: hyper::Error,
    },

    #[error(transparent)]
    Hyper(#[from] hyper::Error),

    #[error("Timed out after {0} seconds")]
    Timeout(u64),

    #[error(transparent)]
    Json(#[from] serde_json::Error),

    #[error("{0}")]
    Api(String),
}

/// Envelope wrapping every response of the Incus REST API
#[derive(Deserialize, Debug)]
struct Response {
    #[serde(rename = "type")]
    response_type: String,
    #[serde(default)]
    error: String,
    metadata: serde_json::Value,
}

#[derive(Deserialize, Debug)]
struct Instance {
    name: String,
    status: String,
    #[serde(rename = "type", default)]
    instance_type: String,
}

#[async_trait]
impl Component for Incus {
    async fn print(self: Box<Self>, _global_config: &GlobalConfig, _width: Option<usize>) {
        println!("{}:", self.title);
        self.print_or_error()
            .await
            .unwrap_or_else(|err| println!("Incus status error: {err}"));
        println!();
    }
    default_prepare!();
}

fn status_color(status: &str) -> String {
    match status {
        "Running" => color::Fg(color::Green).to_string(),
        "Stopped" => color::Fg(color::LightBlack).to_string(),
        "Error" => color::Fg(color::Red).to_string(),
        _ => color::Fg(color::Yellow).to_string(),
    }
}

async fn list_instances(socket: &str, project: Option<&str>) -> Result<Vec<Instance>, IncusError> {
    let mut path = String::from("/1.0/instances?recursion=1");
    if let Some(project) = project {
        path.push_str("&project=");
        path.extend(utf8_percent_encode(project, NON_ALPHANUMERIC));
    }

    let response = Client::unix()
        .get(Uri::new(socket, &path).into())
        .await
        .map_err(|source| IncusError::Connect {
            socket: socket.to_string(),
            source,
        })?;
    // Errors are also returned as JSON
    let response: Response = serde_json::from_slice(&body::to_bytes(response.into_body()).await?)?;
    if response.response_type == "error" {
        return Err(IncusError::Api(response.error));
    }
    Ok(serde_json::from_value(response.metadata)?)
}

impl Incus {
    pub async fn print_or_error(&self) -> Result<(), IncusError> {
        let socket = shellexpand::tilde(self.socket.trim_start_matches("unix://"));
        let instances = tokio::time::timeout(
            Duration::from_secs(self.timeout),
            list_instances(&socket, self.project.as_deref()),
        )
        .await
        .map_err(|_| IncusError::Timeout(self.timeout))??;

        // Show every instance if none are configured
        let rows: Vec<(String, &Instance)> = if self.instances.is_empty() {
            instances
                .iter()
                .map(|instance| {
                    let name = match instance.instance_type.as_str() {
                        "virtual-machine" => format!("{} (VM)", instance.name),
                        _ => instance.name.clone(),
                    };
                    (name, instance)
                })
                .collect()
        } else {
            self.instances
                .iter()
                .filter_map(|IncusInstance { name, display_name }| {
                    match instances.iter().find(|instance| &instance.name == name) {
                        Some(instance) => {
                            Some((display_name.clone().unwrap_or(name.clone()), instance))
                        }
                        None => {
                            println!(
                                "{indent}{color}Warning: Could not find instance `{name}'{reset}",
                                indent = " ".repeat(INDENT_WIDTH),
                                color = color::Fg(color::Yellow),
                                reset = style::Reset,
                            );
                            None
                        }
                    }
                })
                .collect()
        };

        if rows.is_empty() && self.instances.is_empty() {
            println!("{}No instances", " ".repeat(INDENT_WIDTH));
            return Ok(());
        }

        let padding = rows
            .iter()
            .map(|(name, _)| name.chars().count())
            .max()
            .unwrap_or(0);

        for (name, instance) in rows {
            println!(
                "{indent}{name}: {padding}{color}{status}{reset}",
                indent = " ".repeat(INDENT_WIDTH),
                padding = " ".repeat(padding - name.chars().count()),
                color = status_color(&instance.status),
                status = instance.status,
                reset = style::Reset,
            );
        }

        Ok(())
    }
}
