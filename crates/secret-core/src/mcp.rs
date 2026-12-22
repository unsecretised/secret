//! What people do with MCP servers themselves, outside of any chat.

use secret_db::mcp::{self as store, McpServer};
use secret_db::{DbError, audit, begin};
use secret_mcp::{Part, PromptInfo, ResourceInfo};
use secret_settings::keys;
use secret_tools::NewMcpServer;
use secret_types::Actor;
use serde_json::{Map, Value, json};

use crate::approvals::explain;
use crate::engine::Engine;
use crate::{CoreError, Result};

/// Where browsers return to after a sign-in, on Secret's own address.
pub const RETURN_PATH: &str = "/oauth/callback";

impl Engine {
    pub async fn mcp_servers(&self, actor: &Actor) -> Result<Vec<McpServer>> {
        let user_id = actor.user_id.expect("servers belong to users");
        let mut tx = begin(&self.0.pool, actor).await?;
        Ok(store::list(&mut tx, user_id).await?)
    }

    pub async fn mcp_server(&self, actor: &Actor, name: &str) -> Result<McpServer> {
        let all = self.mcp_servers(actor).await?;
        let found = all.into_iter().find(|s| s.name == name);
        found.ok_or(CoreError::NotFound("MCP server"))
    }

    pub async fn save_mcp_server(&self, actor: &Actor, new: NewMcpServer) -> Result<McpServer> {
        if let Some(id) = new.profile_id {
            self.0.memory.profile(actor, id).await?;
        }
        let saved = self.tools().mcp().save(&self.0.pool, actor, new).await;
        saved.map_err(explain)
    }

    pub async fn delete_mcp_server(&self, actor: &Actor, name: &str) -> Result<()> {
        let server = self.mcp_server(actor, name).await?;
        let mut tx = begin(&self.0.pool, actor).await?;
        store::delete(&mut tx, server.id).await?;
        audit::record(&mut tx, actor, "mcp.delete", name, json!({})).await?;
        tx.commit().await.map_err(DbError::from)?;
        self.tools().mcp().forget(server.id);
        Ok(())
    }

    /// Connects now. If that fails, the server says why.
    pub async fn check_mcp_server(&self, actor: &Actor, name: &str) -> Result<McpServer> {
        let server = self.mcp_server(actor, name).await?;
        let ctx = self.context(actor, server.profile_id).await?;
        match self.tools().mcp().check(&ctx, &server).await {
            Ok(()) | Err(secret_tools::ToolError::Said(_)) => self.mcp_server(actor, name).await,
            Err(error) => Err(explain(error)),
        }
    }

    pub async fn begin_mcp_sign_in(
        &self,
        actor: &Actor,
        name: &str,
        client: Option<(String, Option<String>)>,
    ) -> Result<String> {
        let server = self.mcp_server(actor, name).await?;
        let base = self.0.settings.system(keys::PUBLIC_URL).await?;
        let base = base.as_str().expect("validated as text");
        let return_to = format!("{base}{RETURN_PATH}");
        let mcp = self.tools().mcp();
        let begun = mcp.begin_sign_in(actor, &server, &return_to, client).await;
        begun.map_err(explain)
    }

    pub async fn finish_mcp_sign_in(
        &self,
        actor: &Actor,
        name: &str,
        returned: &str,
    ) -> Result<McpServer> {
        let server = self.mcp_server(actor, name).await?;
        let mcp = self.tools().mcp();
        let finished = mcp.finish_sign_in(&self.0.pool, actor, &server, returned);
        finished.await.map_err(explain)?;
        self.check_mcp_server(actor, name).await
    }

    pub async fn mcp_sign_out(&self, actor: &Actor, name: &str) -> Result<()> {
        let server = self.mcp_server(actor, name).await?;
        let mcp = self.tools().mcp();
        let done = mcp.set_sign_in(&self.0.pool, actor, &server, None).await;
        done.map_err(explain)
    }

    pub async fn mcp_resources(&self, actor: &Actor, name: &str) -> Result<Vec<ResourceInfo>> {
        let server = self.mcp_server(actor, name).await?;
        let ctx = self.context(actor, server.profile_id).await?;
        let found = self.tools().mcp().resources(&ctx, &server).await;
        found.map_err(explain)
    }

    pub async fn read_mcp_resource(
        &self,
        actor: &Actor,
        name: &str,
        uri: &str,
    ) -> Result<Vec<Part>> {
        let server = self.mcp_server(actor, name).await?;
        let ctx = self.context(actor, server.profile_id).await?;
        let found = self.tools().mcp().read(&ctx, &server, uri).await;
        found.map_err(explain)
    }

    pub async fn mcp_prompts(&self, actor: &Actor, name: &str) -> Result<Vec<PromptInfo>> {
        let server = self.mcp_server(actor, name).await?;
        let ctx = self.context(actor, server.profile_id).await?;
        let found = self.tools().mcp().prompts(&ctx, &server).await;
        found.map_err(explain)
    }

    pub async fn mcp_prompt(
        &self,
        actor: &Actor,
        name: &str,
        prompt: &str,
        arguments: Map<String, Value>,
    ) -> Result<Vec<(String, Part)>> {
        let server = self.mcp_server(actor, name).await?;
        let ctx = self.context(actor, server.profile_id).await?;
        let mcp = self.tools().mcp();
        let found = mcp.prompt(&ctx, &server, prompt, arguments).await;
        found.map_err(explain)
    }
}
