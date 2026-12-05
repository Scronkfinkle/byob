//! Native bindings: what plugin manifests may name by id and in-tree Rust implements.
//!
//! byob's built-in features are bundled plugins (`byob-bundled`) whose manifests point at
//! in-tree code instead of scripts:
//!
//! - **tools** (`tools[].native`): a tool of the engine's base registry by name
//!   (`EngineConfig::tools`, filled by the app: file tools, `make_chart`, the artifact tools,
//!   the code-running tools). Tools whose instance depends on the chat's artifact types (the
//!   artifact tools) are rebuilt per chat from [`Natives::typed_tools`].
//! - **artifact types** (`artifact_types[].native`): one of the engine's
//!   [`ArtifactTypes`] by id ([`Natives::artifact_types`]: id → content type), with the
//!   manifest's overrides (suffixes, label, describe, pick, guidance file).
//! - **prompt sections** (`system_prompt: {"native": id}`): text an in-tree builder makes
//!   from the chat's artifact types ([`Natives::prompts`]).
//! - **hooks** (`hooks[].native`): in-tree code at a turn pipeline hook point
//!   ([`Natives::hooks`], see [`crate::hooks`]): the prompt contributors, compaction.
//! - **turn tools** (`tools[].native` naming one of [`Natives::turn_tools`]): tools the engine
//!   makes per turn (`delegate`, which needs the turn's agents and models).
//! - **environment providers** (`environments[].native`): `nix`, `pixi`, `mise`, `container`
//!   (`byob_exec::env::NATIVE_PROVIDERS`, [`Natives::environments`]).
//! - **backends** (`"backend": {"native": id}`): a plugin backend in byob's process
//!   ([`Natives::backends`], `byob_plugins::native`), hosted like a process backend.
//!
//! Clients resolve `renderers[].renderer` (`native:<id>`, `web`) against their own registry
//! (`byob_ui_egui::renderers::ArtifactRenderers`). An id nobody registered is a problem of the
//! plugin, never a crash. A base tool, type or section no plugin names is simply always
//! there (third-party in-tree code, tests without bundled plugins).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use crate::hooks::{Event, NativeHook, NativeHookReg, PromptPart};

use byob_plugins::native::NativeFactory;
use byob_tools::{ArtifactTypes, Tool};

/// Makes a tool for a chat's artifact types.
pub type TypedTool = Arc<dyn Fn(&ArtifactTypes) -> Arc<dyn Tool> + Send + Sync>;
/// Makes a system-prompt section for a chat's artifact types.
pub type PromptBuilder = Arc<dyn Fn(&ArtifactTypes) -> String + Send + Sync>;

/// The registries manifests' native ids resolve against (see the module docs).
#[derive(Clone, Default)]
pub struct Natives {
    /// Tools rebuilt for each chat's artifact types, by tool name.
    pub typed_tools: BTreeMap<String, TypedTool>,
    /// Prompt section builders by id.
    pub prompts: BTreeMap<String, PromptBuilder>,
    /// Artifact type ids → content types registered in the engine's [`ArtifactTypes`].
    pub artifact_types: BTreeMap<String, String>,
    /// Hooks by id, with where each sits when no plugin names it.
    pub hooks: BTreeMap<String, NativeHookReg>,
    /// Tools the engine makes for each turn, by name (`delegate`).
    pub turn_tools: BTreeSet<String>,
    /// Workspace environment providers built into byob, by id.
    pub environments: BTreeSet<String>,
    /// Plugin backends in-tree Rust implements (`"backend": {"native": id}`, see
    /// `byob_plugins::native`), by id.
    pub backends: BTreeMap<String, NativeFactory>,
}

impl Natives {
    /// byob's own: the artifact tools, the `artifacts` prompt section and the built-in
    /// artifact types. The app adds `exec` (the code-running section) with [`Self::prompt`].
    pub fn builtin() -> Self {
        let mut n = Self::default();
        let create: TypedTool = Arc::new(|types: &ArtifactTypes| Arc::new(byob_tools::CreateArtifact { types: types.clone() }));
        let update: TypedTool = Arc::new(|types: &ArtifactTypes| Arc::new(byob_tools::UpdateArtifact { types: types.clone() }));
        let read: TypedTool = Arc::new(|types: &ArtifactTypes| Arc::new(byob_tools::ReadArtifact { types: types.clone() }));
        n.typed_tools.insert("create_artifact".into(), create);
        n.typed_tools.insert("update_artifact".into(), update);
        n.typed_tools.insert("read_artifact".into(), read);
        n.prompts.insert("artifacts".into(), Arc::new(ArtifactTypes::prompt));
        for (id, ct) in ArtifactTypes::native_ids() {
            n.artifact_types.insert(id.to_owned(), ct.to_owned());
        }
        for (id, priority, pick) in crate::hooks::prompt_parts() {
            n.hooks.insert(id.to_owned(), NativeHookReg { hook: Arc::new(PromptPart { id, pick }), defaults: vec![(Event::BeforePrompt, priority)] });
        }
        n = n.hook(crate::compact::HOOK, Arc::new(crate::compact::CompactionHook), &[(Event::BeforeRequest, crate::compact::HOOK_PRIORITY)]);
        n = n.hook(crate::plan_hook::HOOK, Arc::new(crate::plan_hook::PlanHook), &[(Event::BeforeRequest, crate::plan_hook::PRIORITY)]);
        n.turn_tools.insert(crate::delegate::TOOL.to_owned());
        n.turn_tools.insert(crate::bench::TOOL.to_owned());
        n.turn_tools.insert(crate::companions::tools::UPDATE_GOAL.to_owned());
        n.turn_tools.insert(crate::companions::rooms::HAND_OFF.to_owned());
        n.environments.extend(["nix", "pixi", "mise", "container"].map(str::to_owned));
        n
    }

    /// These natives plus byob's kernel ones they don't replace: the hooks (prompt
    /// contributors, compaction), the turn tools and the environment providers, which every
    /// engine has whatever the app registered.
    pub fn with_kernel(mut self) -> Self {
        let kernel = Self::builtin();
        for (id, reg) in kernel.hooks {
            self.hooks.entry(id).or_insert(reg);
        }
        self.turn_tools.extend(kernel.turn_tools);
        self.environments.extend(kernel.environments);
        self
    }

    /// Add (or replace) hook `id`; `defaults` is where it runs while no plugin names it.
    pub fn hook(mut self, id: &str, hook: Arc<dyn NativeHook>, defaults: &[(Event, i64)]) -> Self {
        self.hooks.insert(id.to_owned(), NativeHookReg { hook, defaults: defaults.to_vec() });
        self
    }

    /// Add (or replace) native backend `id` (a manifest's `"backend": {"native": id}`).
    pub fn backend(mut self, id: &str, make: NativeFactory) -> Self {
        self.backends.insert(id.to_owned(), make);
        self
    }

    /// Add (or replace) prompt section `id`.
    pub fn prompt(mut self, id: &str, build: impl Fn(&ArtifactTypes) -> String + Send + Sync + 'static) -> Self {
        self.prompts.insert(id.to_owned(), Arc::new(build));
        self
    }
}

/// The bundled plugins of `byob-bundled`, as the engine loads them.
pub fn bundled_plugins() -> Vec<byob_plugins::Embedded> {
    byob_bundled::plugins()
        .into_iter()
        .map(|(id, files)| byob_plugins::Embedded { id: id.to_owned(), files: files.into_iter().map(|(p, t)| (p.to_owned(), t.to_owned())).collect() })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_tools_are_the_artifact_tools() {
        let n = Natives::builtin();
        let types = ArtifactTypes::builtin();
        for name in ["create_artifact", "update_artifact", "read_artifact"] {
            assert_eq!(n.typed_tools[name](&types).spec().name, name);
        }
        assert!(n.prompts["artifacts"](&types).starts_with("Artifacts: "));
        assert_eq!(n.artifact_types["html_app"], byob_protocol::artifact::TYPE_HTML);
    }

    /// Every bundled script or backend tool says what it does: left out, it counts as
    /// `execute` and asks under "Ask before changes" with the label "runs code". The sheet
    /// tools left it out, so merely describing a spreadsheet asked. They only read a sheet
    /// or save new versions of a spreadsheet artifact (never the file it came from), which
    /// is what `create_artifact`/`update_artifact` do, and those are `read`.
    #[test]
    fn bundled_plugin_tools_declare_their_access() {
        use byob_plugins::manifest::{ParseOptions, ToolKind, parse_manifest_str};
        use byob_tools::Access;
        let mut seen = std::collections::BTreeMap::new();
        for (id, files) in byob_bundled::plugins() {
            let text = files.iter().find(|(p, _)| *p == byob_plugins::MANIFEST).map(|(_, t)| *t).unwrap();
            let m = parse_manifest_str(text, ParseOptions { builtin: true, file: None }).unwrap();
            for t in m.tools.iter().filter(|t| !matches!(t.kind, ToolKind::Native(_))) {
                assert!(t.access.is_some(), "{id}: {} doesn't declare its access, so it would ask as \"runs code\"", t.name);
                seen.insert(t.name.clone(), t.access);
            }
        }
        for name in ["create_sheet", "describe_sheet", "read_cells", "write_cells", "fill", "edit_sheet", "format_cells", "chart_sheet"] {
            assert_eq!(seen.get(name), Some(&Some(Access::Read)), "{name}");
        }
    }

    #[test]
    fn bundled_html_guidance_is_the_native_default() {
        let html = byob_bundled::file("html-apps", "guidance.md").unwrap_or_default();
        assert_eq!(html.trim(), byob_tools::artifact_types::html_app::GUIDANCE);
    }
}
