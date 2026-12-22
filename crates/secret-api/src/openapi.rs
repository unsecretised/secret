//! The OpenAPI document. Fixed routes are described by their handlers;
//! per-setting routes are described from the registry.

use secret_settings::{Registry, SettingDef};
use serde_json::{Value, json};
use utoipa::openapi::security::{Http, HttpAuthScheme, SecurityScheme};
use utoipa::{Modify, OpenApi};

use crate::error::ErrorBody;
use crate::settings;

#[derive(OpenApi)]
#[openapi(
    info(title = "Secret", description = "A self-hosted AI agent harness. Send a session or API token as `Authorization: Bearer <token>`."),
    components(schemas(settings::SettingView, settings::WriteResult, ErrorBody)),
    modifiers(&BearerToken),
    security(("bearer" = []))
)]
struct Base;

struct BearerToken;

impl Modify for BearerToken {
    fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
        let scheme = SecurityScheme::Http(Http::new(HttpAuthScheme::Bearer));
        openapi
            .components
            .get_or_insert_default()
            .add_security_scheme("bearer", scheme);
    }
}

pub fn base() -> utoipa::openapi::OpenApi {
    Base::openapi()
}

pub fn with_settings(spec: utoipa::openapi::OpenApi, registry: &Registry) -> Value {
    let mut spec = serde_json::to_value(spec).expect("the document is valid JSON");
    spec["info"]["version"] = json!(env!("CARGO_PKG_VERSION"));
    for def in registry.iter() {
        spec["paths"][format!("/v1/settings/{}", def.key)] = setting_path(def);
    }
    spec
}

fn setting_path(def: &SettingDef) -> Value {
    let reply = |description: &str, schema: &str| {
        json!({
            "description": description,
            "content": { "application/json": {
                "schema": { "$ref": format!("#/components/schemas/{schema}") }
            }}
        })
    };
    let id = def.key.replace('.', "_");
    let scopes: Vec<_> = def.scopes.iter().map(|s| s.as_str()).collect();
    let scope = json!({
        "name": "scope", "in": "query", "required": true,
        "schema": { "type": "string", "enum": scopes }
    });
    let place = |name: &str, what: &str| {
        json!({
            "name": name, "in": "query", "required": false, "description": what,
            "schema": { "type": "string", "format": "uuid" }
        })
    };
    let (mut read_in, mut write_in) = (Vec::new(), vec![scope]);
    for (scope, name) in [("profile", "profile_id"), ("chat", "chat_id")] {
        if scopes.contains(&scope) {
            read_in.push(place(
                name,
                &format!("Show what is in effect for this {scope}."),
            ));
            write_in.push(place(name, &format!("Required if scope is {scope}.")));
        }
    }
    let confirm = json!({
        "name": "confirm", "in": "query", "required": false,
        "description": "Required to be true if the setting needs confirmation.",
        "schema": { "type": "boolean", "default": false }
    });
    write_in.push(confirm);
    let mut value = def.kind.schema();
    value["default"] = (def.default)();
    let write_replies = json!({
        "200": reply("Stored", "WriteResult"),
        "401": reply("Not signed in", "ErrorBody"),
        "403": reply("Not allowed", "ErrorBody"),
        "409": reply("Confirmation required", "ErrorBody"),
        "422": reply("Invalid value or scope", "ErrorBody"),
    });
    json!({
        "get": {
            "tags": ["settings"],
            "operationId": format!("get_{id}"),
            "summary": format!("Read {}", def.key),
            "description": def.summary,
            "parameters": read_in,
            "responses": {
                "200": reply("The value in effect for you", "SettingView"),
                "401": reply("Not signed in", "ErrorBody"),
                "403": reply("Not allowed", "ErrorBody"),
            }
        },
        "put": {
            "tags": ["settings"],
            "operationId": format!("set_{id}"),
            "summary": format!("Change {}", def.key),
            "description": def.summary,
            "parameters": write_in.clone(),
            "requestBody": { "required": true, "content": { "application/json": { "schema": {
                "type": "object",
                "properties": { "value": value, "confirm": { "type": "boolean", "default": false } },
                "required": ["value"],
                "additionalProperties": false
            }}}},
            "responses": write_replies.clone(),
        },
        "delete": {
            "tags": ["settings"],
            "operationId": format!("reset_{id}"),
            "summary": format!("Remove the stored value of {}", def.key),
            "parameters": write_in,
            "responses": write_replies,
        }
    })
}
