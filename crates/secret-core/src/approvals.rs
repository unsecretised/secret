//! Tool calls that wait for the user, the user's rules for tools, and their
//! own tools.

use secret_db::execution::{self, Approval, CustomTool, ToolPolicy};
use secret_db::questions::{self, Question};
use secret_db::runs::Run;
use secret_db::skills::{self, Skill};
use secret_db::{DbError, audit, begin, begin_system, chats, runs};
use secret_settings::{Context, keys};
use secret_tools::NewSkill;
use secret_tools::{NewCustomTool, Outcome, Place, Policy, ToolContext, ToolError, ask};
use secret_types::Actor;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::chats::{Tx, owner};
use crate::engine::Engine;
use crate::{CoreError, Result};

/// What the user says about a tool call.
pub struct Decision {
    pub approve: bool,
    /// Passed on to the assistant.
    pub note: Option<String>,
    /// Do not ask about this tool again in this chat. Changes that affect
    /// security are asked about all the same.
    pub always: bool,
}

pub(crate) fn explain(error: ToolError) -> CoreError {
    match error {
        ToolError::Said(text) => CoreError::Invalid(text),
        ToolError::Internal(error) => {
            tracing::error!(%error, "a tool failed");
            CoreError::Tool
        }
    }
}

impl Engine {
    pub async fn approvals(&self, actor: &Actor) -> Result<Vec<Approval>> {
        let mut tx = begin(&self.0.pool, actor).await?;
        Ok(execution::pending_approvals(&mut tx, owner(actor)).await?)
    }

    pub async fn approval(&self, actor: &Actor, id: Uuid) -> Result<Approval> {
        let mut tx = begin(&self.0.pool, actor).await?;
        let found = execution::approval(&mut tx, owner(actor), id).await?;
        found.ok_or(CoreError::NotFound("approval"))
    }

    /// Only call this for a person, never for the assistant or its code. The
    /// chat goes on once nothing is left to decide.
    pub async fn decide(&self, actor: &Actor, id: Uuid, decision: Decision) -> Result<Approval> {
        let note = decision
            .note
            .map(|n| n.replace('\0', ""))
            .filter(|n| !n.trim().is_empty());
        if note.as_ref().is_some_and(|n| n.chars().count() > 2000) {
            return Err(CoreError::Invalid(
                "note must be at most 2000 characters".into(),
            ));
        }
        let approval = self.approval(actor, id).await?;
        let mut tx = begin(&self.0.pool, actor).await?;
        // Locked first, so that two last decisions cannot miss each other.
        let run = runs::get_for_update(&mut tx, approval.run_id).await?;
        let run = run.ok_or(CoreError::NotFound("approval"))?;
        let state = if decision.approve {
            "approved"
        } else {
            "denied"
        };
        if !execution::decide(&mut tx, id, state, note.as_deref()).await? {
            return Err(CoreError::Decided);
        }
        let arguments = secret_tools::mcp::without_keys(&approval.tool, &approval.arguments);
        let detail = json!({
            "tool": approval.tool, "arguments": arguments, "reason": approval.reason,
            "chat_id": approval.chat_id, "always": decision.always,
        });
        let action = if decision.approve {
            "approval.approve"
        } else {
            "approval.deny"
        };
        audit::record(&mut tx, actor, action, &id.to_string(), detail).await?;
        if decision.approve && decision.always {
            let chat = Some(approval.chat_id);
            execution::set_policy(
                &mut tx,
                run.user_id,
                None,
                chat,
                &approval.tool,
                Some("allow"),
            )
            .await?;
        }
        self.resume_if_settled(&mut tx, &run).await?;
        tx.commit().await.map_err(DbError::from)?;
        self.emit(run.id, "decision", json!({ "id": id, "state": state }))
            .await?;
        self.0.cache.invalidate(run.chat_id);
        self.wake();
        self.approval(actor, id).await
    }

    /// Puts a run back in the queue once nothing is left to decide or answer.
    /// The run must be locked.
    async fn resume_if_settled(&self, tx: &mut Tx, run: &Run) -> Result<()> {
        let approvals = execution::run_approvals(tx, run.id).await?;
        let questions = questions::of_run(tx, run.id).await?;
        let open = approvals.iter().any(|a| a.state == "pending")
            || questions.iter().any(|q| q.state == "pending");
        if run.state == "waiting" && !open {
            runs::resume(tx, run.id).await?;
            chats::set_message_status(tx, run.message_id, "queued").await?;
        }
        Ok(())
    }

    // ---- Questions ----

    pub async fn questions(&self, actor: &Actor) -> Result<Vec<Question>> {
        let mut tx = begin(&self.0.pool, actor).await?;
        Ok(questions::pending(&mut tx, owner(actor)).await?)
    }

    pub async fn question(&self, actor: &Actor, id: Uuid) -> Result<Question> {
        let mut tx = begin(&self.0.pool, actor).await?;
        let found = questions::get(&mut tx, owner(actor), id).await?;
        found.ok_or(CoreError::NotFound("question"))
    }

    /// Answers what the assistant asked, or declines to with `None`. The chat
    /// then goes on.
    pub async fn answer_question(
        &self,
        actor: &Actor,
        id: Uuid,
        answers: Option<Vec<ask::Answer>>,
    ) -> Result<Question> {
        let question = self.question(actor, id).await?;
        let answers = match answers {
            None => None,
            Some(answers) => {
                let asked: Vec<ask::Question> =
                    serde_json::from_value(question.questions).expect("checked when asked");
                ask::check_answers(&asked, &answers).map_err(CoreError::Invalid)?;
                let clean = answers.into_iter().map(|a| ask::Answer {
                    text: a.text.map(|t| t.replace('\0', "")),
                    ..a
                });
                Some(json!(clean.collect::<Vec<_>>()))
            }
        };
        let mut tx = begin(&self.0.pool, actor).await?;
        let run = runs::get_for_update(&mut tx, question.run_id).await?;
        let run = run.ok_or(CoreError::NotFound("question"))?;
        if !questions::settle(&mut tx, id, answers.as_ref()).await? {
            return Err(CoreError::Decided);
        }
        self.resume_if_settled(&mut tx, &run).await?;
        tx.commit().await.map_err(DbError::from)?;
        self.emit(run.id, "answer", json!({ "id": id, "answers": answers }))
            .await?;
        self.0.cache.invalidate(run.chat_id);
        self.wake();
        self.question(actor, id).await
    }

    // ---- Rules ----

    /// The user's own rules, and those of a profile or chat if given.
    pub async fn tool_policies(
        &self,
        actor: &Actor,
        profile_id: Option<Uuid>,
        chat_id: Option<Uuid>,
    ) -> Result<Vec<ToolPolicy>> {
        let mut tx = begin(&self.0.pool, actor).await?;
        Ok(execution::policies(&mut tx, owner(actor), profile_id, chat_id).await?)
    }

    /// `None` returns to the tool's default.
    pub async fn set_tool_policy(
        &self,
        actor: &Actor,
        profile_id: Option<Uuid>,
        chat_id: Option<Uuid>,
        tool: &str,
        policy: Option<Policy>,
    ) -> Result<()> {
        let user_id = owner(actor);
        if profile_id.is_some() && chat_id.is_some() {
            return Err(CoreError::Invalid(
                "give a profile or a chat, not both".into(),
            ));
        }
        if let Some(id) = profile_id {
            self.0.memory.profile(actor, id).await?;
        }
        let mut tx = begin(&self.0.pool, actor).await?;
        if let Some(id) = chat_id {
            let chat = chats::get(&mut tx, user_id, id).await?;
            chat.ok_or(CoreError::NotFound("chat"))?;
        }
        let exists = self.0.tools.names().contains(&tool)
            || execution::custom_tool(&mut tx, user_id, tool)
                .await?
                .is_some()
            || secret_db::mcp::list(&mut tx, user_id)
                .await?
                .iter()
                .flat_map(secret_tools::mcp::known_tools)
                .any(|t| t.spec.name == tool);
        if !exists && policy.is_some() {
            return Err(CoreError::NotFound("tool"));
        }
        let policy = policy.map(Policy::as_str);
        execution::set_policy(&mut tx, user_id, profile_id, chat_id, tool, policy).await?;
        let detail = json!({ "policy": policy, "profile_id": profile_id, "chat_id": chat_id });
        audit::record(&mut tx, actor, "tool.policy", tool, detail).await?;
        Ok(tx.commit().await.map_err(DbError::from)?)
    }

    // ---- Custom tools ----

    pub async fn custom_tools(&self, actor: &Actor) -> Result<Vec<CustomTool>> {
        let mut tx = begin(&self.0.pool, actor).await?;
        Ok(execution::custom_tools(&mut tx, owner(actor)).await?)
    }

    /// Newest first. The one in use is marked in `custom_tool`.
    pub async fn custom_tool_versions(&self, actor: &Actor, name: &str) -> Result<Vec<CustomTool>> {
        let mut tx = begin(&self.0.pool, actor).await?;
        let all = execution::custom_tool_versions(&mut tx, owner(actor), name).await?;
        if all.is_empty() {
            return Err(CoreError::NotFound("tool"));
        }
        Ok(all)
    }

    pub async fn custom_tool(&self, actor: &Actor, name: &str) -> Result<CustomTool> {
        let mut tx = begin(&self.0.pool, actor).await?;
        let found = execution::custom_tool(&mut tx, owner(actor), name).await?;
        found.ok_or(CoreError::NotFound("tool"))
    }

    pub async fn save_custom_tool(&self, actor: &Actor, new: NewCustomTool) -> Result<CustomTool> {
        if let Some(id) = new.profile_id {
            self.0.memory.profile(actor, id).await?;
        }
        let saved = secret_tools::save_custom_tool(&self.0.pool, &self.0.tools, actor, new).await;
        saved.map_err(explain)
    }

    pub async fn change_custom_tool(
        &self,
        actor: &Actor,
        name: &str,
        enabled: Option<bool>,
        version: Option<i32>,
    ) -> Result<CustomTool> {
        let mut tx = begin(&self.0.pool, actor).await?;
        if !execution::change_custom_tool(&mut tx, owner(actor), name, enabled, version).await? {
            return Err(CoreError::NotFound("tool or version"));
        }
        let detail = json!({ "enabled": enabled, "version": version });
        audit::record(&mut tx, actor, "tool.change", name, detail).await?;
        tx.commit().await.map_err(DbError::from)?;
        self.custom_tool(actor, name).await
    }

    pub async fn delete_custom_tool(&self, actor: &Actor, name: &str) -> Result<()> {
        let mut tx = begin(&self.0.pool, actor).await?;
        if !execution::delete_custom_tool(&mut tx, owner(actor), name).await? {
            return Err(CoreError::NotFound("tool"));
        }
        audit::record(&mut tx, actor, "tool.delete", name, json!({})).await?;
        Ok(tx.commit().await.map_err(DbError::from)?)
    }

    /// Runs a custom tool once, outside of any chat, also if it is turned off.
    /// Only call this for a person: asking for it is the approval.
    pub async fn test_custom_tool(
        &self,
        actor: &Actor,
        name: &str,
        arguments: &Value,
    ) -> Result<Outcome> {
        let tool = self.custom_tool(actor, name).await?;
        let ctx = self.context(actor, tool.profile_id).await?;
        Ok(self.0.tools.test(&ctx, &tool, arguments).await)
    }

    /// Signs a user out of every site in their browser.
    pub async fn erase_browser(&self, actor: &Actor) -> Result<()> {
        let ctx = self.context(actor, None).await?;
        self.tools().browsers().erase(&ctx).await.map_err(explain)
    }

    /// For what people do themselves, outside of any chat.
    pub(crate) async fn context(
        &self,
        actor: &Actor,
        profile_id: Option<Uuid>,
    ) -> Result<ToolContext> {
        let place = Context {
            user: actor.user_id,
            profile: profile_id,
            chat: None,
        };
        let use_sandbox = self
            .0
            .settings
            .get(actor, &place, keys::USE_SANDBOX)
            .await?;
        let engine = self.clone();
        Ok(ToolContext {
            pool: self.0.pool.clone(),
            memory: self.0.memory.clone(),
            settings: self.0.settings.clone(),
            tools: self.0.tools.clone(),
            actor: *actor,
            space: self.0.memory.space(actor, profile_id).await?,
            profile_id,
            chat_id: None,
            message_id: None,
            uses_memory: true,
            allowed: None,
            skills: None,
            mcp_servers: None,
            place: Place::of(actor, use_sandbox.value == json!(true)),
            confirmed: false,
            changed: std::sync::Arc::new(move || engine.memory_changed()),
        })
    }

    // ---- Skills ----

    pub async fn skills(&self, actor: &Actor) -> Result<Vec<Skill>> {
        let mut tx = begin(&self.0.pool, actor).await?;
        Ok(skills::list(&mut tx, owner(actor)).await?)
    }

    pub async fn skill(&self, actor: &Actor, name: &str) -> Result<Skill> {
        let mut tx = begin(&self.0.pool, actor).await?;
        let found = skills::get(&mut tx, owner(actor), name).await?;
        found.ok_or(CoreError::NotFound("skill"))
    }

    pub async fn save_skill(&self, actor: &Actor, new: NewSkill) -> Result<Skill> {
        if let Some(id) = new.profile_id {
            self.0.memory.profile(actor, id).await?;
        }
        let saved = secret_tools::save_skill(&self.0.pool, actor, new).await;
        saved.map_err(explain)
    }

    pub async fn delete_skill(&self, actor: &Actor, name: &str) -> Result<()> {
        let mut tx = begin(&self.0.pool, actor).await?;
        if !skills::delete(&mut tx, owner(actor), name).await? {
            return Err(CoreError::NotFound("skill"));
        }
        audit::record(&mut tx, actor, "skill.delete", name, json!({})).await?;
        Ok(tx.commit().await.map_err(DbError::from)?)
    }

    /// Deletes what a user had outside the database. Call it after deleting
    /// the user, with the commands they had.
    pub async fn forget_user(&self, user_id: Uuid, commands: &[Uuid]) {
        self.commands().forget_user(user_id, commands).await;
        self.files().forget_user(user_id).await;
    }

    /// The commands whose output [`forget_user`](Self::forget_user) deletes.
    pub async fn command_ids(&self, user_id: Uuid) -> Result<Vec<Uuid>> {
        let mut tx = begin_system(&self.0.pool).await?;
        let all = execution::commands(&mut tx, user_id, None, None, None, i64::MAX).await?;
        Ok(all.into_iter().map(|c| c.id).collect())
    }
}
