use zed_extension_api::{self as zed, StartDebuggingRequestArgumentsRequest as Request};

struct KotlinDap;

impl zed::Extension for KotlinDap {
    fn new() -> Self {
        Self
    }

    fn dap_locator_create_scenario(
        &mut self,
        locator: String,
        mut task: zed::TaskTemplate,
        label: String,
        adapter: String,
    ) -> Option<zed::DebugScenario> {
        let [script, language, scope] = task.args.as_slice() else {
            return None;
        };
        if locator != "ferron-junit"
            || task.command != "python3"
            || script != ".zed/ferron-junit.py"
            || !matches!(scope.as_str(), "class" | "method" | "invocation")
        {
            return None;
        }
        let mut config = zed::serde_json::json!({
            "request": "attach", "hostName": "127.0.0.1", "port": 5005
        });
        match (language.as_str(), adapter.as_str()) {
            ("java", "Java") => {}
            ("kotlin", "KotlinJvm") => {
                config["projectRoot"] = "$ZED_WORKTREE_ROOT".into();
                config["timeout"] = 5000.into();
            }
            _ => return None,
        }
        task.args.push("--debug".into());
        Some(zed::DebugScenario {
            label,
            adapter,
            build: Some(zed::BuildTaskDefinition::Template(
                zed::BuildTaskDefinitionTemplatePayload {
                    locator_name: None,
                    template: task,
                },
            )),
            config: config.to_string(),
            tcp_connection: None,
        })
    }

    fn dap_request_kind(
        &mut self,
        _: String,
        config: zed::serde_json::Value,
    ) -> Result<Request, String> {
        match config.get("request").and_then(|value| value.as_str()) {
            Some("launch") => Ok(Request::Launch),
            Some("attach") => Ok(Request::Attach),
            _ => Err("KotlinJvm requires request launch or attach".into()),
        }
    }

    fn get_dap_binary(
        &mut self,
        _: String,
        task: zed::DebugTaskDefinition,
        path: Option<String>,
        worktree: &zed::Worktree,
    ) -> Result<zed::DebugAdapterBinary, String> {
        let config = zed::serde_json::from_str(&task.config).map_err(|error| error.to_string())?;
        let request = self.dap_request_kind(task.adapter, config)?;
        let command = path
            .or_else(|| worktree.which("kotlin-debug-adapter"))
            .ok_or("Install kotlin-debug-adapter in PATH or set dap.KotlinJvm.binary")?;
        Ok(zed::DebugAdapterBinary {
            command: Some(command),
            arguments: Vec::new(),
            envs: worktree.shell_env(),
            cwd: Some(worktree.root_path()),
            connection: None,
            request_args: zed::StartDebuggingRequestArguments {
                configuration: task.config,
                request,
            },
        })
    }
}

zed::register_extension!(KotlinDap);
