use crate::Selection;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Channel {
    Hub,
    Mcp,
    Acp,
}

pub struct Consent {
    pub selection: Selection,
    pub channel: Channel,
}

#[derive(Default)]
pub struct Access {
    pub(crate) user_enabled: bool,
    pub(crate) project_disabled: bool,
    pub(crate) file_disabled: bool,
    pub(crate) trusted: bool,
    pub(crate) local: bool,
    pub(crate) consent: Option<Consent>,
}

impl Access {
    pub fn session_permitted(&self, selection: &Selection) -> bool {
        if selection.machine == "local" {
            return self.permits(selection, Channel::Hub);
        }
        !self.local
            && selection.machine.starts_with("ssh://")
            && self.enabled()
            && self
                .consent
                .as_ref()
                .is_some_and(|grant| grant.selection == *selection && grant.channel == Channel::Hub)
    }

    fn allowed(&self) -> bool {
        self.enabled() && self.local
    }

    fn enabled(&self) -> bool {
        self.user_enabled && !self.project_disabled && !self.file_disabled && self.trusted
    }

    #[cfg(feature = "ferron")]
    pub fn project_permitted(
        project: &project::Project,
        path: &project::ProjectPath,
        cx: &gpui::App,
    ) -> bool {
        Self::for_project(project, path, None, cx).allowed()
    }

    pub fn permits(&self, selection: &Selection, channel: Channel) -> bool {
        self.allowed()
            && self
                .consent
                .as_ref()
                .is_some_and(|grant| grant.selection == *selection && grant.channel == channel)
    }

    #[cfg(feature = "ferron")]
    pub fn for_project(
        project: &project::Project,
        path: &project::ProjectPath,
        consent: Option<Consent>,
        cx: &gpui::App,
    ) -> Self {
        use project::{DisableAiSettings, trusted_worktrees::TrustedWorktrees};
        use settings::{Settings, SettingsLocation, SettingsStore};
        use util::rel_path::RelPath;

        let Some(worktree) = project.worktree_for_id(path.worktree_id, cx) else {
            return Self::default();
        };
        let root = worktree.read(cx).abs_path();
        let location = SettingsLocation {
            worktree_id: path.worktree_id,
            path: &RelPath::empty_arc(),
        };
        Self {
            user_enabled: cx
                .global::<SettingsStore>()
                .raw_user_settings()
                .is_some_and(|user| {
                    user.content.project.disable_ai == Some(settings::SaturatingBool(false))
                })
                && !DisableAiSettings::get_global(cx).disable_ai,
            project_disabled: DisableAiSettings::get(Some(location), cx).disable_ai,
            file_disabled: DisableAiSettings::get(Some(path.into()), cx).disable_ai,
            trusted: TrustedWorktrees::try_get_global(cx).is_some()
                && !TrustedWorktrees::has_restricted_worktrees(&project.worktree_store(), cx),
            local: project.is_local() && worktree.read(cx).is_local(),
            consent: consent.filter(|grant| grant.selection.canonical_root == root.as_ref()),
        }
    }
}
