use std::collections::{HashMap, HashSet};
use std::fmt;

use serde::Serialize;
use twilight_cache_inmemory::ResourceType;
use twilight_gateway::{EventTypeFlags, Intents};
use twilight_model::application::command::{Command, CommandType};
use twilight_model::id::{
    marker::{GuildMarker, UserMarker},
    Id,
};

use super::module::{CommandDescriptor, ModuleManifest};

const RESERVED_MODULE_IDS: &[&str] = &["health", "modules", "notices"];
const MAX_CHAT_INPUT_COMMANDS_PER_SCOPE: usize = 100;
const MAX_CONTEXT_MENU_COMMANDS_PER_SCOPE: usize = 5;

fn command_type_limit(kind: CommandType) -> usize {
    match kind {
        CommandType::User | CommandType::Message => MAX_CONTEXT_MENU_COMMANDS_PER_SCOPE,
        _ => MAX_CHAT_INPUT_COMMANDS_PER_SCOPE,
    }
}

#[derive(Debug)]
pub enum RegistryError {
    ReservedModuleId(String),
    DuplicateModule(String),
    IdMismatch {
        folder: String,
        manifest_id: String,
    },
    EmptyToken {
        module_id: String,
        bot_id: Id<UserMarker>,
    },
    InvalidToken {
        module_id: String,
        bot_id: Id<UserMarker>,
    },
    TokenMismatch {
        bot_id: Id<UserMarker>,
        existing_modules: Vec<String>,
        conflicting_module: String,
    },
    EmptyCommandName {
        module_id: String,
    },
    DuplicateCommand {
        name: String,
        existing_module: String,
        conflicting_module: String,
    },
    DuplicateSlashCommand {
        bot_id: Id<UserMarker>,
        guild_id: Option<Id<GuildMarker>>,
        name: String,
    },
    UnknownBot {
        bot_id: Id<UserMarker>,
        name: String,
    },
    EmptySlashCommandName {
        bot_id: Id<UserMarker>,
        guild_id: Option<Id<GuildMarker>>,
    },
    InvalidSlashCommandName {
        bot_id: Id<UserMarker>,
        guild_id: Option<Id<GuildMarker>>,
        name: String,
    },
    TooManySlashCommands {
        bot_id: Id<UserMarker>,
        guild_id: Option<Id<GuildMarker>>,
        kind: CommandType,
        limit: usize,
        count: usize,
    },
}

impl fmt::Display for RegistryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ReservedModuleId(id) => {
                write!(f, "module id '{id}' is reserved by the shell API (/api/v1/{id})")
            }
            Self::DuplicateModule(id) => {
                write!(f, "duplicate module registration for '{id}'")
            }
            Self::IdMismatch {
                folder,
                manifest_id,
            } => write!(
                f,
                "module folder '{folder}' does not match manifest.id '{manifest_id}'"
            ),
            Self::EmptyToken { module_id, bot_id } => {
                            write!(f, "module '{module_id}' provided an empty token for bot {bot_id}")
                        }
                        Self::InvalidToken { module_id, bot_id } => {
                            write!(
                                f,
                                "module '{module_id}' provided a token containing whitespace or control characters for bot {bot_id}"
                            )
                        }
            Self::TokenMismatch {
                bot_id,
                existing_modules,
                conflicting_module,
            } => write!(
                f,
                "token mismatch for bot {bot_id}: module '{conflicting_module}' disagrees with {:?}",
                existing_modules
            ),
            Self::EmptyCommandName { module_id } => {
                write!(f, "module '{module_id}' declared a command with an empty name")
            }
            Self::DuplicateCommand {
                name,
                existing_module,
                conflicting_module,
            } => write!(
                f,
                "duplicate command '{name}': declared by both '{existing_module}' and '{conflicting_module}'"
            ),
            Self::DuplicateSlashCommand {
                bot_id,
                guild_id,
                name,
            } => write!(
                f,
                "duplicate slash command '/{name}' registered for bot {bot_id} (guild={guild_id:?})"
            ),
            Self::UnknownBot { bot_id, name } => write!(
                            f,
                            "slash command '/{name}' targets unregistered bot {bot_id}"
                        ),
                        Self::EmptySlashCommandName { bot_id, guild_id } => write!(
                            f,
                            "slash command with an empty name registered for bot {bot_id} (guild={guild_id:?})"
                        ),
                        Self::InvalidSlashCommandName {
                                        bot_id,
                                        guild_id,
                                        name,
                                    } => write!(
                                        f,
                                        "slash command '{name}' for bot {bot_id} (guild={guild_id:?}) has leading or trailing whitespace"
                                    ),
                                    Self::TooManySlashCommands {
                                        bot_id,
                                        guild_id,
                                        kind,
                                        limit,
                                        count,
                                    } => write!(
                                        f,
                                        "bot {bot_id} (guild={guild_id:?}) exceeds Discord's limit of {limit} {kind:?} commands (got {count})"
                                    ),
        }
    }
}

impl std::error::Error for RegistryError {}

#[derive(Clone)]
pub struct MergedBotConfig {
    #[allow(dead_code)]
    pub bot_id: Id<UserMarker>,
    pub token: String,
    pub intents: Intents,
    pub event_types: EventTypeFlags,
    pub cache_resources: ResourceType,
    pub used_by: Vec<String>,
}

impl fmt::Debug for MergedBotConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MergedBotConfig")
            .field("bot_id", &self.bot_id)
            .field("token", &"<redacted>")
            .field("intents", &self.intents)
            .field("event_types", &self.event_types)
            .field("cache_resources", &self.cache_resources)
            .field("used_by", &self.used_by)
            .finish()
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct ModuleSummary {
    pub id: String,
    pub name: String,
    pub version: String,
    pub bot_ids: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct CommandSummary {
    pub module_id: String,
    pub name: String,
    pub description: String,
    pub supports_slash: bool,
    pub supports_prefix: bool,
    pub default_allow: bool,
}

pub type SlashCommandBatches =
    HashMap<Id<UserMarker>, HashMap<Option<Id<GuildMarker>>, Vec<Command>>>;

#[derive(Debug, Default)]
pub struct BotRegistry {
    bots: HashMap<Id<UserMarker>, MergedBotConfig>,
    modules: Vec<ModuleSummary>,
    commands: Vec<CommandSummary>,
    slash_batches: SlashCommandBatches,
}

impl BotRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register_manifest(
        &mut self,
        folder_id: &str,
        manifest: ModuleManifest,
    ) -> Result<(), RegistryError> {
        if RESERVED_MODULE_IDS.contains(&folder_id) {
            return Err(RegistryError::ReservedModuleId(folder_id.to_owned()));
        }

        if manifest.id != folder_id {
            return Err(RegistryError::IdMismatch {
                folder: folder_id.to_owned(),
                manifest_id: manifest.id.to_owned(),
            });
        }

        if self.modules.iter().any(|m| m.id == manifest.id) {
            return Err(RegistryError::DuplicateModule(manifest.id.to_owned()));
        }

        // Validate the entire manifest before mutating registry state.
        let mut staged_tokens: HashMap<Id<UserMarker>, String> = HashMap::new();
        for decl in &manifest.bots {
            let token = decl.token.trim().to_owned();
            if token.is_empty() {
                return Err(RegistryError::EmptyToken {
                    module_id: manifest.id.to_owned(),
                    bot_id: decl.bot_id,
                });
            }
            if token.chars().any(|c| c.is_whitespace() || c.is_control()) {
                return Err(RegistryError::InvalidToken {
                    module_id: manifest.id.to_owned(),
                    bot_id: decl.bot_id,
                });
            }

            if let Some(existing) = self.bots.get(&decl.bot_id) {
                if existing.token != token {
                    return Err(RegistryError::TokenMismatch {
                        bot_id: decl.bot_id,
                        existing_modules: existing.used_by.clone(),
                        conflicting_module: manifest.id.to_owned(),
                    });
                }
            } else if let Some(prev_in_manifest) = staged_tokens.get(&decl.bot_id) {
                if prev_in_manifest != &token {
                    return Err(RegistryError::TokenMismatch {
                        bot_id: decl.bot_id,
                        existing_modules: vec![manifest.id.to_owned()],
                        conflicting_module: manifest.id.to_owned(),
                    });
                }
            } else {
                staged_tokens.insert(decl.bot_id, token);
            }
        }

        let mut bot_ids = Vec::with_capacity(manifest.bots.len());
        for decl in manifest.bots {
            let token = decl.token.trim().to_owned();
            let id_str = decl.bot_id.to_string();
            if !bot_ids.contains(&id_str) {
                bot_ids.push(id_str);
            }

            if let Some(existing) = self.bots.get_mut(&decl.bot_id) {
                existing.intents |= decl.intents;
                existing.event_types |= decl.event_types;
                existing.cache_resources |= decl.cache_resources;
                if !existing.used_by.iter().any(|m| m == manifest.id) {
                    existing.used_by.push(manifest.id.to_owned());
                }
            } else {
                self.bots.insert(
                    decl.bot_id,
                    MergedBotConfig {
                        bot_id: decl.bot_id,
                        token,
                        intents: decl.intents,
                        event_types: decl.event_types,
                        cache_resources: decl.cache_resources,
                        used_by: vec![manifest.id.to_owned()],
                    },
                );
            }
        }

        self.modules.push(ModuleSummary {
            id: manifest.id.to_owned(),
            name: manifest.name.to_owned(),
            version: manifest.version.to_owned(),
            bot_ids,
        });

        Ok(())
    }

    pub fn register_commands(
        &mut self,
        module_id: &str,
        descriptors: Vec<CommandDescriptor>,
    ) -> Result<(), RegistryError> {
        let mut staged = Vec::with_capacity(descriptors.len());
        let mut seen_in_batch: HashSet<String> = HashSet::with_capacity(descriptors.len());

        for desc in descriptors {
            let name = desc.name.trim().to_ascii_lowercase();
            if name.is_empty() {
                return Err(RegistryError::EmptyCommandName {
                    module_id: module_id.to_owned(),
                });
            }
            if let Some(existing) = self.commands.iter().find(|c| c.name == name) {
                return Err(RegistryError::DuplicateCommand {
                    name,
                    existing_module: existing.module_id.clone(),
                    conflicting_module: module_id.to_owned(),
                });
            }
            if !seen_in_batch.insert(name.clone()) {
                return Err(RegistryError::DuplicateCommand {
                    name,
                    existing_module: module_id.to_owned(),
                    conflicting_module: module_id.to_owned(),
                });
            }

            staged.push(CommandSummary {
                module_id: module_id.to_owned(),
                name,
                description: desc.description.to_owned(),
                supports_slash: desc.supports_slash,
                supports_prefix: desc.supports_prefix,
                default_allow: desc.default_allow,
            });
        }

        self.commands.extend(staged);
        Ok(())
    }

    pub fn register_slash_commands(
        &mut self,
        entries: Vec<(Id<UserMarker>, Option<Id<GuildMarker>>, Command)>,
    ) -> Result<(), RegistryError> {
        type SlashScopeKey = (Id<UserMarker>, Option<Id<GuildMarker>>, CommandType);
        type SlashSeenKey = (SlashScopeKey, String);

        let mut seen_in_batch: HashSet<SlashSeenKey> = HashSet::with_capacity(entries.len());
        let mut scope_counts: HashMap<SlashScopeKey, usize> = HashMap::new();

        for (bot_id, guild_id, command) in &entries {
            if !self.bots.contains_key(bot_id) {
                return Err(RegistryError::UnknownBot {
                    bot_id: *bot_id,
                    name: command.name.clone(),
                });
            }

            let trimmed = command.name.trim();
            if trimmed.is_empty() {
                return Err(RegistryError::EmptySlashCommandName {
                    bot_id: *bot_id,
                    guild_id: *guild_id,
                });
            }
            if trimmed != command.name {
                return Err(RegistryError::InvalidSlashCommandName {
                    bot_id: *bot_id,
                    guild_id: *guild_id,
                    name: command.name.clone(),
                });
            }

            let norm = trimmed.to_ascii_lowercase();
            let existing_list = self
                .slash_batches
                .get(bot_id)
                .and_then(|per_bot| per_bot.get(guild_id));
            let exists = existing_list.is_some_and(|list| {
                list.iter()
                    .any(|c| c.kind == command.kind && c.name.trim().to_ascii_lowercase() == norm)
            });
            let scope_key: SlashScopeKey = (*bot_id, *guild_id, command.kind);
            if exists || !seen_in_batch.insert((scope_key, norm)) {
                return Err(RegistryError::DuplicateSlashCommand {
                    bot_id: *bot_id,
                    guild_id: *guild_id,
                    name: command.name.clone(),
                });
            }

            let existing_len = existing_list.map_or(0, |list| {
                list.iter().filter(|c| c.kind == command.kind).count()
            });
            let total = scope_counts
                .entry((*bot_id, *guild_id, command.kind))
                .or_insert(existing_len);
            *total += 1;
            let limit = command_type_limit(command.kind);
            if *total > limit {
                return Err(RegistryError::TooManySlashCommands {
                    bot_id: *bot_id,
                    guild_id: *guild_id,
                    kind: command.kind,
                    limit,
                    count: *total,
                });
            }
        }

        for (bot_id, guild_id, command) in entries {
            let per_bot = self.slash_batches.entry(bot_id).or_default();
            per_bot.entry(guild_id).or_default().push(command);
        }
        Ok(())
    }

    pub fn bots(&self) -> &HashMap<Id<UserMarker>, MergedBotConfig> {
        &self.bots
    }

    pub fn modules(&self) -> &[ModuleSummary] {
        &self.modules
    }

    pub fn commands(&self) -> &[CommandSummary] {
        &self.commands
    }

    pub fn slash_batches(&self) -> &SlashCommandBatches {
        &self.slash_batches
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::module::BotDeclaration;

    fn sample_cmd(name: &'static str) -> CommandDescriptor {
        CommandDescriptor {
            name,
            description: "desc",
            supports_slash: true,
            supports_prefix: false,
            default_allow: false,
        }
    }

    fn dummy_slash(name: &str) -> Command {
        serde_json::from_value(serde_json::json!({
            "name": name,
            "description": "test command",
            "type": 1,
            "version": "1"
        }))
        .expect("valid test Command JSON")
    }

    #[test]
    fn merged_bot_config_debug_redacts_token() {
        let cfg = MergedBotConfig {
            bot_id: Id::new(1),
            token: "secret_merged_token".to_owned(),
            intents: Intents::empty(),
            event_types: EventTypeFlags::empty(),
            cache_resources: ResourceType::empty(),
            used_by: vec!["mod_a".to_owned()],
        };
        let rendered = format!("{cfg:?}");
        assert!(!rendered.contains("secret_merged_token"));
        assert!(rendered.contains("<redacted>"));
    }

    #[test]
    fn deduplicates_shared_bot_and_merges_flags() {
        let mut reg = BotRegistry::new();
        let bot_id = Id::new(100);

        reg.register_manifest(
            "mod_a",
            ModuleManifest {
                id: "mod_a",
                name: "Mod A",
                version: "1.0.0",
                bots: vec![BotDeclaration {
                    bot_id,
                    token: "secret_tok".into(),
                    intents: Intents::GUILDS,
                    event_types: EventTypeFlags::INTERACTION_CREATE,
                    cache_resources: ResourceType::GUILD,
                }],
            },
        )
        .unwrap();

        reg.register_manifest(
            "mod_b",
            ModuleManifest {
                id: "mod_b",
                name: "Mod B",
                version: "1.0.0",
                bots: vec![BotDeclaration {
                    bot_id,
                    token: "  secret_tok  ".into(),
                    intents: Intents::GUILD_MESSAGES,
                    event_types: EventTypeFlags::MESSAGE_CREATE,
                    cache_resources: ResourceType::ROLE,
                }],
            },
        )
        .unwrap();

        assert_eq!(reg.bots().len(), 1);
        let merged = reg.bots().get(&bot_id).unwrap();
        assert_eq!(merged.intents, Intents::GUILDS | Intents::GUILD_MESSAGES);
        assert_eq!(
            merged.event_types,
            EventTypeFlags::INTERACTION_CREATE | EventTypeFlags::MESSAGE_CREATE
        );
        assert_eq!(
            merged.cache_resources,
            ResourceType::GUILD | ResourceType::ROLE
        );
        assert_eq!(merged.used_by, vec!["mod_a", "mod_b"]);
    }

    #[test]
    fn rejects_conflicting_tokens_for_same_bot() {
        let mut reg = BotRegistry::new();
        let bot_id = Id::new(100);

        reg.register_manifest(
            "mod_a",
            ModuleManifest {
                id: "mod_a",
                name: "Mod A",
                version: "1.0.0",
                bots: vec![BotDeclaration {
                    bot_id,
                    token: "tok_one".into(),
                    intents: Intents::GUILDS,
                    event_types: EventTypeFlags::empty(),
                    cache_resources: ResourceType::empty(),
                }],
            },
        )
        .unwrap();

        let err = reg
            .register_manifest(
                "mod_b",
                ModuleManifest {
                    id: "mod_b",
                    name: "Mod B",
                    version: "1.0.0",
                    bots: vec![BotDeclaration {
                        bot_id,
                        token: "tok_two".into(),
                        intents: Intents::GUILDS,
                        event_types: EventTypeFlags::empty(),
                        cache_resources: ResourceType::empty(),
                    }],
                },
            )
            .unwrap_err();

        assert!(matches!(err, RegistryError::TokenMismatch { .. }));
    }

    #[test]
    fn rejects_reserved_module_ids_and_folder_mismatch() {
        let mut reg = BotRegistry::new();

        for reserved in ["health", "modules", "notices"] {
            let err = reg
                .register_manifest(
                    reserved,
                    ModuleManifest {
                        id: "other",
                        name: "Bad",
                        version: "1.0.0",
                        bots: vec![],
                    },
                )
                .unwrap_err();
            assert!(matches!(err, RegistryError::ReservedModuleId(_)));
        }

        let mismatch = reg
            .register_manifest(
                "actual_folder",
                ModuleManifest {
                    id: "wrong_id",
                    name: "Bad",
                    version: "1.0.0",
                    bots: vec![],
                },
            )
            .unwrap_err();
        assert!(matches!(mismatch, RegistryError::IdMismatch { .. }));
    }

    #[test]
    fn rejects_duplicate_command_names_case_insensitive() {
        let mut reg = BotRegistry::new();
        reg.register_commands("mod_a", vec![sample_cmd("def")])
            .unwrap();

        let dup = reg
            .register_commands("mod_b", vec![sample_cmd(" DEF ")])
            .unwrap_err();
        assert!(matches!(dup, RegistryError::DuplicateCommand { .. }));
    }

    #[test]
    fn register_commands_does_not_partially_mutate_on_error() {
        let mut reg = BotRegistry::new();
        let err = reg
            .register_commands("mod_a", vec![sample_cmd("alpha"), sample_cmd("  ")])
            .unwrap_err();
        assert!(matches!(err, RegistryError::EmptyCommandName { .. }));
        assert!(reg.commands().is_empty());
    }

    #[test]
    fn rejects_duplicate_slash_commands_per_bot_and_guild() {
        let mut reg = BotRegistry::new();
        let bot = Id::new(1);
        let g1 = Some(Id::new(10));
        let g2 = Some(Id::new(20));

        reg.register_manifest(
            "mod_a",
            ModuleManifest {
                id: "mod_a",
                name: "Mod A",
                version: "1.0.0",
                bots: vec![BotDeclaration {
                    bot_id: bot,
                    token: "tok".into(),
                    intents: Intents::empty(),
                    event_types: EventTypeFlags::empty(),
                    cache_resources: ResourceType::empty(),
                }],
            },
        )
        .unwrap();

        reg.register_slash_commands(vec![(bot, g1, dummy_slash("ping"))])
            .unwrap();
        // Same name in a different guild is fine
        reg.register_slash_commands(vec![(bot, g2, dummy_slash("ping"))])
            .unwrap();

        // Same name (case-insensitive) in the same guild for the same bot must fail atomically
        let dup = reg
            .register_slash_commands(vec![
                (bot, g1, dummy_slash("fresh")),
                (bot, g1, dummy_slash("PING")),
            ])
            .unwrap_err();
        assert!(matches!(dup, RegistryError::DuplicateSlashCommand { .. }));
        assert_eq!(reg.slash_batches()[&bot][&g1].len(), 1);
    }

    #[test]
    fn rejects_unknown_bot_empty_and_over_limit_slash_commands() {
        let mut reg = BotRegistry::new();
        let bot = Id::new(1);

        let unknown = reg
            .register_slash_commands(vec![(bot, None, dummy_slash("ping"))])
            .unwrap_err();
        assert!(matches!(unknown, RegistryError::UnknownBot { .. }));

        reg.register_manifest(
            "mod_a",
            ModuleManifest {
                id: "mod_a",
                name: "Mod A",
                version: "1.0.0",
                bots: vec![BotDeclaration {
                    bot_id: bot,
                    token: "tok".into(),
                    intents: Intents::empty(),
                    event_types: EventTypeFlags::empty(),
                    cache_resources: ResourceType::empty(),
                }],
            },
        )
        .unwrap();

        let empty = reg
            .register_slash_commands(vec![(bot, None, dummy_slash("   "))])
            .unwrap_err();
        assert!(matches!(empty, RegistryError::EmptySlashCommandName { .. }));

        let too_many: Vec<_> = (0..=MAX_CHAT_INPUT_COMMANDS_PER_SCOPE)
            .map(|i| (bot, None, dummy_slash(&format!("cmd_{i}"))))
            .collect();
        let overflow = reg.register_slash_commands(too_many).unwrap_err();
        assert!(matches!(
            overflow,
            RegistryError::TooManySlashCommands { .. }
        ));
        assert!(reg.slash_batches().is_empty());
    }

    #[test]
    fn rejects_invalid_tokens_untrimmed_names_and_per_type_context_menu_overflow() {
        let mut reg = BotRegistry::new();
        let bot = Id::new(1);

        let bad_tok = reg
            .register_manifest(
                "mod_a",
                ModuleManifest {
                    id: "mod_a",
                    name: "Mod A",
                    version: "1.0.0",
                    bots: vec![BotDeclaration {
                        bot_id: bot,
                        token: "tok with space".into(),
                        intents: Intents::empty(),
                        event_types: EventTypeFlags::empty(),
                        cache_resources: ResourceType::empty(),
                    }],
                },
            )
            .unwrap_err();
        assert!(matches!(bad_tok, RegistryError::InvalidToken { .. }));

        reg.register_manifest(
            "mod_a",
            ModuleManifest {
                id: "mod_a",
                name: "Mod A",
                version: "1.0.0",
                bots: vec![BotDeclaration {
                    bot_id: bot,
                    token: "valid_tok".into(),
                    intents: Intents::empty(),
                    event_types: EventTypeFlags::empty(),
                    cache_resources: ResourceType::empty(),
                }],
            },
        )
        .unwrap();

        let padded = reg
            .register_slash_commands(vec![(bot, None, dummy_slash(" ping "))])
            .unwrap_err();
        assert!(matches!(
            padded,
            RegistryError::InvalidSlashCommandName { .. }
        ));

        let user_cmds: Vec<_> = (0..=MAX_CONTEXT_MENU_COMMANDS_PER_SCOPE)
            .map(|i| {
                let cmd: Command = serde_json::from_value(serde_json::json!({
                    "name": format!("user_{i}"),
                    "description": "",
                    "type": 2, // User context menu
                    "version": "1"
                }))
                .unwrap();
                (bot, None, cmd)
            })
            .collect();
        let overflow = reg.register_slash_commands(user_cmds).unwrap_err();
        assert!(matches!(
            overflow,
            RegistryError::TooManySlashCommands {
                kind: CommandType::User,
                limit: 5,
                ..
            }
        ));
    }
}
