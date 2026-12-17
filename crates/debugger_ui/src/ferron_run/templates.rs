use serde_json::{Value, json};

pub(super) const PYTHON: &str = "$ZED_CUSTOM_PYTHON_ACTIVE_ZED_TOOLCHAIN";

pub(super) struct Template {
    pub name: &'static str,
    pub recommended: bool,
    pub value: Value,
}

pub(super) fn catalog(debug: bool, files: &[String], windows: bool) -> Vec<Template> {
    let has = |markers: &[&str]| {
        files.iter().any(|file| {
            markers
                .iter()
                .any(|marker| file == marker || marker.starts_with('.') && file.ends_with(marker))
        })
    };
    let python = has(&["pyproject.toml", "requirements.txt", ".py", ".venv"]);
    let rust = has(&["Cargo.toml"]);
    let go = has(&["go.mod", "go.work", ".go"]);
    let node = has(&["package.json"]);
    let maven = has(&["pom.xml"]);
    let gradle = has(&[
        "build.gradle",
        "build.gradle.kts",
        "settings.gradle",
        "settings.gradle.kts",
    ]);
    let mut entries = Vec::new();
    let mut add = |name, recommended, mut value: Value| {
        value["label"] = json!(name);
        value["cwd"] = json!("$ZED_WORKTREE_ROOT");
        if debug && value.get("request").is_none() {
            value["request"] = json!("launch");
        }
        entries.push(Template {
            name,
            recommended,
            value,
        });
    };
    if debug {
        add(
            "Python · Script",
            python,
            json!({"adapter":"Debugpy","python":PYTHON,"program":"$ZED_FILE","justMyCode":true}),
        );
        add(
            "Python · pytest",
            python,
            json!({"adapter":"Debugpy","python":PYTHON,"module":"pytest","args":["-q","-s"]}),
        );
        add(
            "Python · Module",
            python,
            json!({"adapter":"Debugpy","python":PYTHON,"module":"main"}),
        );
        add(
            "Rust · Cargo",
            rust,
            json!({"adapter":if cfg!(target_os="linux") {"GDB"} else {"CodeLLDB"},"build":{"command":"cargo","args":["build"]}}),
        );
        add(
            "Go · Delve",
            go,
            json!({"adapter":"Delve","mode":"debug","program":"$ZED_WORKTREE_ROOT"}),
        );
        add(
            "Go · Test",
            go,
            json!({"adapter":"Delve","mode":"test","program":"$ZED_WORKTREE_ROOT"}),
        );
        add(
            "Node.js · Script",
            node,
            json!({"adapter":"JavaScript","type":"pwa-node","program":"$ZED_FILE"}),
        );
        add(
            "Java · Application",
            maven || gradle,
            json!({"adapter":"Java","mainClass":"Main","console":"internalConsole"}),
        );
        for (name, adapter, suggest) in [
            ("Java · JUnit attach", "Java", maven || gradle),
            ("Kotlin · JVM attach", "KotlinJvm", gradle),
        ] {
            add(
                name,
                suggest,
                json!({"adapter":adapter,"request":"attach","hostName":"127.0.0.1","port":5005}),
            );
        }
    } else {
        let mut task = |name, recommended, command: &str, args: &[&str]| {
            add(name, recommended, json!({"command":command,"args":args}))
        };
        task("Python · Script", python, PYTHON, &["\"$ZED_FILE\""]);
        task("Python · Module", python, PYTHON, &["-m", "main"]);
        task("Python · pytest", python, PYTHON, &["-m", "pytest", "-q"]);
        task(
            "Python · Django",
            has(&["manage.py"]),
            PYTHON,
            &["manage.py", "runserver"],
        );
        task(
            "Python · FastAPI",
            python,
            PYTHON,
            &["-m", "uvicorn", "main:app", "--reload"],
        );
        for action in ["run", "test", "build", "clippy"] {
            let name = match action {
                "run" => "Cargo · Run",
                "test" => "Cargo · Test",
                "build" => "Cargo · Build",
                _ => "Cargo · Clippy",
            };
            task(name, rust, "cargo", &[action]);
        }
        task("Go · Run", go, "go", &["run", "."]);
        task("Go · Build", go, "go", &["build", "./..."]);
        task("Go · Test", go, "go", &["test", "./..."]);
        task("Node.js · Script", node, "node", &["\"$ZED_FILE\""]);
        task("npm · Dev", node, "npm", &["run", "dev"]);
        task("npm · Test", node, "npm", &["test"]);
        task("TypeScript · Check", node, "npm", &["run", "check"]);
        task(
            "Node.js · Jest",
            has(&["jest.config.js", "jest.config.ts"]),
            "npm",
            &["exec", "--offline", "--yes=false", "--", "jest"],
        );
        task(
            "Node.js · Vitest",
            has(&["vitest.config.js", "vitest.config.ts"]),
            "npm",
            &["exec", "--offline", "--yes=false", "--", "vitest", "run"],
        );
        task(
            "Java · Application",
            has(&[".java"]),
            "java",
            &["\"$ZED_FILE\""],
        );
        task("Maven · Package", maven, "mvn", &["package"]);
        task("Maven · JUnit", maven, "mvn", &["test"]);
        task("Maven · Spring Boot", maven, "mvn", &["spring-boot:run"]);
        let wrapper = if windows && has(&["gradlew.bat"]) {
            ".\\gradlew.bat"
        } else if !windows && has(&["gradlew"]) {
            "./gradlew"
        } else {
            "gradle"
        };
        task("Gradle · Java / Kotlin", gradle, wrapper, &["run"]);
        task("Gradle · JUnit", gradle, wrapper, &["test"]);
        task("Gradle · Build", gradle, wrapper, &["build"]);
        task("Shell · Script", has(&[".sh"]), "bash", &["\"$ZED_FILE\""]);
        task(
            "Docker · Build",
            has(&["Dockerfile"]),
            "docker",
            &["build", "."],
        );
        task(
            "Docker Compose · Up",
            has(&[
                "compose.yaml",
                "compose.yml",
                "docker-compose.yml",
                "docker-compose.yaml",
            ]),
            "docker",
            &["compose", "up"],
        );
    }
    entries.sort_by_key(|entry| !entry.recommended);
    entries
}

pub(super) fn unique_name(name: &str, items: &[Value]) -> String {
    let mut candidate = name.to_owned();
    let mut suffix = 2;
    while items
        .iter()
        .any(|item| item.get("label").and_then(Value::as_str) == Some(candidate.as_str()))
    {
        candidate = format!("{name} ({suffix})");
        suffix += 1;
    }
    candidate
}
