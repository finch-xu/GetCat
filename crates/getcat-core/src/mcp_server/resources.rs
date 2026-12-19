//! Read-only MCP resources exposing workspace lists, environments, and saved requests.

use serde_json::{Value, json};

use super::McpServerConfig;
use super::tools::{
    build_environments_json, build_request_detail_json, build_requests_index_json,
    build_workspaces_json,
};

const URI_WORKSPACES: &str = "getcat://workspaces";
const URI_ENVIRONMENTS: &str = "getcat://environments";
const URI_REQUESTS: &str = "getcat://requests";
const URI_REQUEST_PREFIX: &str = "getcat://requests/";

/// Returns the static MCP `resources/list` catalog.
pub fn list_resources() -> Value {
    json!([
        {
            "uri": URI_WORKSPACES,
            "name": "GetCat Workspaces",
            "description": "Local and external GetCat workspaces available to this MCP server.",
            "mimeType": "application/json"
        },
        {
            "uri": URI_ENVIRONMENTS,
            "name": "Active Workspace Environments",
            "description": "Global variables and environments with all secret values redacted.",
            "mimeType": "application/json"
        },
        {
            "uri": URI_REQUESTS,
            "name": "Active Workspace Requests",
            "description": "Index of folders and saved requests in the active workspace.",
            "mimeType": "application/json"
        }
    ])
}

/// Resolves and returns a JSON resource payload for `resources/read`.
pub fn read_resource(config: &McpServerConfig, uri: &str) -> Result<Value, String> {
    let payload = if uri == URI_WORKSPACES {
        build_workspaces_json(config)?
    } else if uri == URI_ENVIRONMENTS {
        build_environments_json(config, None)?
    } else if uri == URI_REQUESTS {
        build_requests_index_json(config, None, None, None, None, None, 200)?
    } else if let Some(id) = uri.strip_prefix(URI_REQUEST_PREFIX) {
        let id = id.trim();
        if id.is_empty() {
            return Err(format!("invalid resource URI: {uri}"));
        }
        build_request_detail_json(config, None, Some(id), None, true)?
    } else {
        return Err(format!("resource not found: {uri}"));
    };

    let text = serde_json::to_string_pretty(&payload)
        .map_err(|e| format!("failed to serialize resource: {e}"))?;
    Ok(json!({
        "contents": [{
            "uri": uri,
            "mimeType": "application/json",
            "text": text,
        }]
    }))
}
