use std::error::Error;
use std::future::Future;
use std::pin::Pin;

use axum::Router;
use twilight_cache_inmemory::ResourceType;
use twilight_gateway::{EventTypeFlags, Intents};
use twilight_model::application::command::Command;
use twilight_model::id::{
    marker::{GuildMarker, UserMarker},
    Id,
};

use super::config::ModuleEnv;
use super::context::ShellHandle;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
pub type ModuleError = Box<dyn Error + Send + Sync>;

/// Bot requirement declared by a module at startup.
#[derive(Clone)]
pub struct BotDeclaration {
    pub bot_id: Id<UserMarker>,
    pub token: String,
    pub intents: Intents,
    pub event_types: EventTypeFlags,
    pub cache_resources: ResourceType,
}

impl std::fmt::Debug for BotDeclaration {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BotDeclaration")
            .field("bot_id", &self.bot_id)
            .field("token", &"<redacted>")
            .field("intents", &self.intents)
            .field("event_types", &self.event_types)
            .field("cache_resources", &self.cache_resources)
            .finish()
    }
}

/// Self-declared command metadata exposed for access control & introspection.
#[derive(Clone, Debug)]
pub struct CommandDescriptor {
    pub name: &'static str,
    pub description: &'static str,
    pub supports_slash: bool,
    pub supports_prefix: bool,
    pub default_allow: bool,
}

/// Self-declared module metadata and resource requirements.
#[derive(Clone, Debug)]
pub struct ModuleManifest {
    pub id: &'static str,
    pub name: &'static str,
    pub version: &'static str,
    pub bots: Vec<BotDeclaration>,
}

/// Contract every drop-in folder under `src/modules/<id>/mod.rs` must implement.
pub trait ShellModule: Send + Sync {
    fn manifest(&self, env: &ModuleEnv) -> Result<ModuleManifest, ModuleError>;

    /// Optional command descriptors exposed to `shell.commands()`.
    fn commands(&self) -> Vec<CommandDescriptor> {
        Vec::new()
    }

    /// Optional slash commands registered atomically by the shell per `(BotID, Option<GuildID>)`.
    /// Prevents modules sharing the same BotID from overwriting each other's commands.
    fn slash_commands(
        &self,
        _env: &ModuleEnv,
    ) -> Vec<(Id<UserMarker>, Option<Id<GuildMarker>>, Command)> {
        Vec::new()
    }

    /// Optional dashboard REST/SSE routes mounted automatically at `/api/v1/<module_id>/...`.
    /// Must call `.with_state(...)` before returning so the Router is stateless (`Router<()>`).
    fn routes(&self, _shell: ShellHandle, _env: ModuleEnv) -> Option<Router> {
        None
    }

    fn start(
        &self,
        shell: ShellHandle,
        env: ModuleEnv,
    ) -> BoxFuture<'static, Result<(), ModuleError>>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bot_declaration_debug_redacts_token() {
        let decl = BotDeclaration {
            bot_id: Id::new(1),
            token: "super_secret_bot_token".to_owned(),
            intents: Intents::empty(),
            event_types: EventTypeFlags::empty(),
            cache_resources: ResourceType::empty(),
        };
        let rendered = format!("{decl:?}");
        assert!(!rendered.contains("super_secret_bot_token"));
        assert!(rendered.contains("<redacted>"));
    }
}
