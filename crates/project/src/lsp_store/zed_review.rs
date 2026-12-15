use std::{
    path::{Path, PathBuf},
    sync::{Arc, LazyLock},
};

use anyhow::{Context as _, Result, bail, ensure};
use async_trait::async_trait;
use collections::HashMap;
use futures::{FutureExt, lock::OwnedMutexGuard};
use gpui::AsyncApp;
use language::{
    DynLspInstaller, LanguageRegistry, LanguageServerBinaryLocations, LspAdapter,
    LspAdapterDelegate, Toolchain,
};
use lsp::{LanguageServerBinary, LanguageServerBinaryOptions, LanguageServerName};
use util::{ResultExt, command, paths::SanitizedPath};

const NAME: &str = "zed-review";
const DATA: &str = "ZED_REVIEW_DATA";
const PROFILE: &str = "ZED_REVIEW_PROFILE";
const CLI: &str = "ZED_REVIEW_CLI";

// Keep the same language names as Zed Review's extension manifest.
#[rustfmt::skip]
const LANGUAGES: &[&str] = &[
    "Plain Text", "Markdown", "Diff", "Git Commit", "AsciiDoc", "ReStructuredText",
    "PHP", "Blade", "Twig", "HTML", "CSS", "SCSS", "Less", "Vue.js", "Svelte",
    "Astro", "JavaScript", "TypeScript", "TSX", "JSX", "GraphQL",
    "Python", "Ruby", "ERB", "HTML+ERB", "Perl", "Lua", "R", "Julia",
    "Rust", "Go", "Go Mod", "Go Work", "C", "C++", "C#", "Objective-C",
    "Java", "Kotlin", "Scala", "Groovy", "Swift", "Dart", "Zig", "Nim",
    "Elixir", "HEEx", "Erlang", "Clojure", "Haskell", "OCaml", "F#", "Gleam",
    "Shell Script", "Fish", "PowerShell", "Makefile", "CMake", "Dockerfile",
    "Docker Compose", "Terraform", "Terraform Vars", "HCL", "Nix", "Ansible",
    "Helm", "SQL", "Proto", "JSON", "JSONC", "YAML", "TOML", "XML", "INI", "Env",
];

pub(super) struct ZedReview {
    executable: PathBuf,
    data: PathBuf,
    launcher_env: HashMap<String, String>,
}

static ADAPTER: LazyLock<Option<Arc<ZedReview>>> = LazyLock::new(|| {
    let data = std::env::var(DATA).ok()?;
    if !Path::new(&data).is_absolute() {
        return None;
    }
    let mut launcher_env = HashMap::from_iter([
        ("PATH".into(), std::env::var("PATH").log_err()?),
        (DATA.into(), data.clone()),
    ]);
    for key in [PROFILE, CLI] {
        if let Ok(value) = std::env::var(key)
            && Path::new(&value).is_absolute()
        {
            launcher_env.insert(key.into(), value);
        }
    }
    Some(Arc::new(ZedReview {
        executable: std::env::current_exe()
            .and_then(|path| path.canonicalize())
            .log_err()?,
        launcher_env,
        data: data.into(),
    }))
});

// On GUI startup Zed replaces PATH from the user's login shell. Preserve
// the launcher's GitHub and GitLab clients.
pub fn capture_zed_review_launcher() {
    LazyLock::force(&ADAPTER);
}

pub fn can_browse_zed_reviews() -> bool {
    ADAPTER.as_ref().is_some_and(|adapter| {
        adapter.launcher_env.contains_key(PROFILE)
            && (cfg!(target_os = "macos") || adapter.launcher_env.contains_key(CLI))
    })
}

fn review_command() -> Result<command::Command> {
    let adapter = ADAPTER
        .as_ref()
        .context("Lanceur Zed Review introuvable.")?;
    let mut command = command::new_command(&adapter.executable);
    command
        .envs(&adapter.launcher_env)
        .current_dir(&adapter.data)
        .stdin(command::Stdio::null())
        .stdout(command::Stdio::null())
        .stderr(command::Stdio::null())
        .arg("--review");
    Ok(command)
}

pub fn open_zed_review_library() -> Result<()> {
    // The editor exits as soon as the last window closes. The picker must
    // outlive it and start on local recents without contacting a provider.
    review_command()?
        .kill_on_drop(false)
        .spawn()
        .context("Impossible de rouvrir les revues récentes.")?;
    Ok(())
}

pub async fn browse_zed_reviews(root: Option<Arc<Path>>) -> Result<()> {
    let mut command = review_command()?;
    command.arg("--browse");
    if let Some(root) = root
        && ADAPTER
            .as_ref()
            .is_some_and(|adapter| adapter.accepts(&root))
        && let Some(id) = root.parent().and_then(Path::file_name)
    {
        command.arg(id);
    }
    let status = command
        .status()
        .await
        .context("Impossible d’ouvrir les revues.")?;
    ensure!(
        status.success(),
        "Le sélecteur de revues a quitté de façon inattendue."
    );
    Ok(())
}

pub fn register_zed_review(languages: &LanguageRegistry) {
    if let Some(adapter) = ADAPTER.as_ref() {
        for &language in LANGUAGES {
            languages.register_lsp_adapter(language.into(), adapter.clone());
        }
    }
}

pub(super) fn for_server(name: &LanguageServerName) -> Option<&'static ZedReview> {
    if name.0 == NAME {
        ADAPTER.as_deref()
    } else {
        None
    }
}

impl ZedReview {
    pub(super) fn accepts(&self, root: &Path) -> bool {
        let root = SanitizedPath::new(root).as_path();
        let Some(folder) = root.parent() else {
            return false;
        };
        root.ends_with("checkout")
            && folder.file_name().is_some_and(|key| {
                let bytes = key.as_encoded_bytes();
                bytes.len() == 32 && bytes.iter().all(u8::is_ascii_hexdigit)
            })
            && self.data.canonicalize().is_ok_and(|data| {
                let reviews = SanitizedPath::new(&data).as_path().join("reviews");
                folder.parent() == Some(reviews.as_path())
                    && !SanitizedPath::new(&self.executable)
                        .as_path()
                        .starts_with(&reviews)
            })
            && root
                .canonicalize()
                .is_ok_and(|path| SanitizedPath::new(&path).as_path() == root)
            && root.is_dir()
            && ["review.json", "zed.json"].iter().all(|file| {
                folder
                    .join(file)
                    .symlink_metadata()
                    .is_ok_and(|metadata| metadata.is_file())
            })
    }

    fn command(&self, root: &Path) -> Result<LanguageServerBinary> {
        // A trust prompt may have been open since we selected this adapter.
        ensure!(self.accepts(root), "Invalid Zed Review checkout");
        let path = self.executable.canonicalize()?;
        ensure!(
            path == self.executable && path.is_file(),
            "Invalid Zed Review executable"
        );
        Ok(LanguageServerBinary {
            path,
            arguments: vec!["--zed-lsp".into(), root.as_os_str().to_owned()],
            env: Some(self.launcher_env.clone()),
        })
    }
}

#[async_trait(?Send)]
impl LspAdapter for ZedReview {
    fn name(&self) -> LanguageServerName {
        LanguageServerName(NAME.into())
    }

    fn underline_diagnostic(&self, _: &lsp::Diagnostic) -> bool {
        false
    }
}

#[async_trait(?Send)]
impl DynLspInstaller for ZedReview {
    fn get_language_server_command(
        self: Arc<Self>,
        delegate: Arc<dyn LspAdapterDelegate>,
        _: Option<Toolchain>,
        _: LanguageServerBinaryOptions,
        _: OwnedMutexGuard<Option<(bool, LanguageServerBinary)>>,
        _: AsyncApp,
    ) -> LanguageServerBinaryLocations {
        async move { (self.command(delegate.worktree_root_path()), None) }.boxed_local()
    }

    async fn try_fetch_server_binary(
        &self,
        _: &Arc<dyn LspAdapterDelegate>,
        _: PathBuf,
        _: bool,
        _: &mut AsyncApp,
    ) -> Result<LanguageServerBinary> {
        bail!("Zed Review is built into Zed")
    }
}
