use zed_extension_api::{
    self as zed, LanguageServerId, Result,
    serde_json::{Value, json},
};

struct Sonar;

impl zed::Extension for Sonar {
    fn new() -> Self {
        Self
    }

    fn language_server_command(
        &mut self,
        _: &LanguageServerId,
        worktree: &zed::Worktree,
    ) -> Result<zed::Command> {
        let command = worktree
            .which("ferron-sonar")
            .ok_or("Add the Ferron Sonar bin directory to PATH")?;
        Ok(zed::Command {
            command,
            args: Vec::new(),
            env: Default::default(),
        })
    }

    fn language_server_initialization_options(
        &mut self,
        _: &LanguageServerId,
        _: &zed::Worktree,
    ) -> Result<Option<Value>> {
        Ok(Some(json!({
            "productKey": "ferron",
            "productName": "Ferron Sonar",
            "productVersion": env!("CARGO_PKG_VERSION"),
            "workspaceName": "Ferron",
            "additionalAttributes": {}
        })))
    }

    fn language_server_workspace_configuration(
        &mut self,
        _: &LanguageServerId,
        _: &zed::Worktree,
    ) -> Result<Option<Value>> {
        Ok(Some(json!({"sonarlint":{"disableTelemetry":true}})))
    }
}

zed::register_extension!(Sonar);
