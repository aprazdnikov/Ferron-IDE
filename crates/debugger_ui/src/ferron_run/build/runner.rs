use super::{
    model::{Group, Mode, Step, System},
    sdk,
};
use crate::ferron_run::new_project::tool;
use anyhow::{Context as _, Result, ensure};
use futures::{
    SinkExt, TryStreamExt,
    channel::mpsc,
    io::{AsyncBufReadExt, BufReader},
};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};
use util::command::Stdio;
#[cfg(target_os = "macos")]
use util::command::{Child, new_command};
#[cfg(not(target_os = "macos"))]
use util::{command::new_std_command as new_command, process::Child};

struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        if let Err(error) = self.0.kill() {
            log::warn!("Failed to stop build process tree: {error}");
        }
    }
}

#[derive(Clone)]
pub(super) struct Spec {
    pub root: PathBuf,
    pub module: String,
    pub system: System,
    pub mode: Mode,
    pub failed: Vec<String>,
    pub selected: Option<PathBuf>,
}
pub(super) enum Message {
    TreeSystem(System),
    Line(String),
    Truncated,
    FailedCommand(String, Option<i32>),
    Coverage(String, usize, Vec<(u32, bool)>, bool),
    TestDetail(String, String, Option<super::model::Location>),
    Stage(String),
    Finished(String, f32),
    Done(Result<()>),
}
pub(super) struct Stop(pub Arc<AtomicBool>);
impl Drop for Stop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}
type Sender = mpsc::Sender<Message>;

fn test_lines(
    reader: impl futures::io::AsyncRead + Unpin,
) -> impl futures::Stream<Item = std::io::Result<String>> {
    use futures::io::AsyncBufReadExt as _;
    let state = (BufReader::new(reader), Vec::<u8>::new());
    futures::stream::try_unfold(state, |(mut reader, mut line)| async move {
        let mut started = None;
        loop {
            let bytes = reader.fill_buf().await?;
            if bytes.is_empty() && line.is_empty() {
                return Ok(None);
            }
            let newline = bytes.iter().position(|byte| *byte == b'\n');
            let length = newline.unwrap_or(bytes.len());
            line.extend(
                bytes
                    .iter()
                    .take(length)
                    .take(16001usize.saturating_sub(line.len())),
            );
            let finished = newline.is_some() || bytes.is_empty();
            reader.consume_unpin(length + usize::from(newline.is_some()));
            if finished {
                let mut text = String::from_utf8_lossy(&line)
                    .trim_end_matches('\r')
                    .to_owned();
                if let Some(started) = started
                    && let Some((_, _, None)) = super::model::test_result(&text)
                {
                    let elapsed = Instant::now().duration_since(started);
                    text.push_str(&format!(" <{:.6}s>", elapsed.as_secs_f64()));
                }
                line.clear();
                return Ok(Some((text, (reader, line))));
            }
            if line.starts_with(b"test ") && line.ends_with(b" ... ") {
                started.get_or_insert_with(Instant::now);
            }
        }
    })
}

pub(super) async fn execute(
    executor: &gpui::BackgroundExecutor,
    root: &Path,
    step: Step,
    mut sender: Sender,
    stop: Arc<AtomicBool>,
    siblings: Option<Arc<AtomicBool>>,
) -> Result<()> {
    let cancelled = || {
        stop.load(Ordering::Acquire)
            || siblings
                .as_ref()
                .is_some_and(|flag| flag.load(Ordering::Acquire))
    };
    if cancelled() {
        return Ok(());
    }
    let start = Instant::now();
    let cwd = root.join(&step.cwd);
    let program = if Path::new(&step.program).components().count() > 1 {
        cwd.join(&step.program)
    } else {
        tool(&step.program, None)?
    };
    let title = program
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    sender.send(Message::Stage(title.clone())).await?;
    let timed = step
        .env
        .get("RUST_TEST_THREADS")
        .is_some_and(|threads| threads == "1");
    let display = format!("{} {}", title, step.args.join(" "));
    let mut command = new_command(program);
    command.current_dir(&cwd).args(&step.args).envs(step.env);
    #[cfg(not(target_os = "macos"))]
    let mut process = Process(Child::spawn(
        command,
        Stdio::null(),
        Stdio::piped(),
        Stdio::piped(),
    )?);
    #[cfg(target_os = "macos")]
    let mut process = Process(
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn_with_process_group(true)?,
    );
    let child = &mut process.0;
    let output = child.stdout.take().context("Missing stdout")?;
    let errors = child.stderr.take().context("Missing stderr")?;
    let output = if timed {
        futures::future::Either::Left(Box::pin(test_lines(output)))
    } else {
        futures::future::Either::Right(BufReader::new(output).lines())
    };
    let mut lines = futures::stream::select(output, BufReader::new(errors).lines());
    let mut finished = false;
    loop {
        if cancelled() {
            child.kill()?;
            child.status().await?;
            return Ok(());
        }
        if finished {
            if let Some(status) = child.try_status()? {
                sender
                    .send(Message::Finished(title, start.elapsed().as_secs_f32()))
                    .await?;
                if !status.success() {
                    sender
                        .send(Message::FailedCommand(display, status.code()))
                        .await?;
                    anyhow::bail!("{status}");
                }
                return Ok(());
            }
            executor.timer(std::time::Duration::from_millis(60)).await;
        } else {
            let timer = executor.timer(std::time::Duration::from_millis(80));
            if let futures::future::Either::Left((item, _)) =
                futures::future::select(lines.try_next(), timer).await
            {
                if let Some(line) = item? {
                    if line.chars().nth(4000).is_some() {
                        sender.send(Message::Truncated).await?;
                    }
                    sender
                        .send(Message::Line(line.chars().take(4000).collect()))
                        .await?;
                } else {
                    finished = true;
                }
            }
        }
    }
}

pub(super) async fn run(
    executor: &gpui::BackgroundExecutor,
    spec: Spec,
    sender: Sender,
    stop: Arc<AtomicBool>,
) -> Result<()> {
    let root = &spec.root;
    if spec.mode == Mode::Group {
        let group = Group::read(root)?;
        for step in group.before {
            execute(executor, root, step, sender.clone(), stop.clone(), None).await?;
        }
        let siblings = Arc::new(AtomicBool::new(false));
        let jobs = group.run.into_iter().map(|step| {
            let siblings = siblings.clone();
            let stop = stop.clone();
            let sender = sender.clone();
            async move {
                let result =
                    execute(executor, root, step, sender, stop, Some(siblings.clone())).await;
                if result.is_err() {
                    siblings.store(true, Ordering::Release);
                }
                result
            }
        });
        futures::future::join_all(jobs)
            .await
            .into_iter()
            .collect::<Result<Vec<_>>>()?;
        return Ok(());
    }
    if spec.mode == Mode::Coverage {
        return super::reports::coverage(root, sender).await;
    }
    let system = match spec.system {
        System::Npm | System::Pnpm | System::Yarn => System::node(root)?,
        system => system,
    };
    if spec.mode == Mode::Tree {
        let workspace = root
            .ancestors()
            .nth(Path::new(&spec.module).components().count())
            .context("Invalid module")?;
        if !spec.module.is_empty() {
            ensure!(
                root.canonicalize()?.starts_with(workspace.canonicalize()?),
                "Invalid module"
            );
        }
        if matches!(system, System::Npm | System::Pnpm | System::Yarn) {
            sender.clone().send(Message::TreeSystem(system)).await?;
        } else {
            ensure!(
                System::detect(|file| root
                    .join(file)
                    .symlink_metadata()
                    .is_ok_and(|metadata| metadata.is_file()))
                .contains(&system),
                "Unsupported manifest"
            );
        }
        super::reports::declarations(root, workspace, system, sender.clone()).await?;
    }
    let bin = spec.selected.as_deref().and_then(Path::parent);
    let mut env = collections::HashMap::default();
    // Stable libtest flushes a test name before execution only in serial mode.
    if system == System::Cargo
        && spec.mode == Mode::Test
        && std::env::var_os("RUST_TEST_THREADS").is_none()
    {
        env.insert("RUST_TEST_THREADS".into(), "1".into());
    }
    if let Some(selected) = &spec.selected {
        ensure!(
            selected.is_file(),
            "SDK unavailable: {}",
            selected.display()
        );
        system.kind().set_env(selected, &mut env)?;
    }
    let program = if let Some(wrapper) = system
        .wrapper()
        .map(|file| root.join(file))
        .filter(|path| path.is_file() && !path.is_symlink())
    {
        wrapper
    } else if let Some(path) = spec.selected.as_ref().filter(|_| system == System::Python) {
        path.clone()
    } else if system == System::Python && sdk::python_in(&root.join(".venv")).is_file() {
        sdk::python_in(&root.join(".venv"))
    } else {
        tool(system.program(), bin)?
    };
    let step = Step {
        program: program.to_string_lossy().into_owned(),
        args: system.args(spec.mode, &spec.failed)?,
        env: env.into_iter().collect(),
        cwd: PathBuf::new(),
    };
    let started = std::time::SystemTime::now();
    let result = execute(executor, root, step, sender.clone(), stop, None).await;
    if spec.mode == Mode::Test && matches!(system, System::Maven | System::Gradle) {
        super::reports::junit(root, started, sender).await?;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::StreamExt;
    use std::fs;

    async fn collect(
        root: &Path,
        system: System,
        mode: Mode,
        failed: Vec<String>,
    ) -> (Result<()>, Vec<String>) {
        let spec = Spec {
            root: root.to_owned(),
            module: String::new(),
            system,
            mode,
            failed,
            selected: None,
        };
        let (sender, receiver) = mpsc::channel(16);
        let reader = receiver
            .filter_map(|message| async move {
                if let Message::Line(line) = message {
                    Some(line)
                } else {
                    None
                }
            })
            .collect::<Vec<_>>();
        let executor = gpui::BackgroundExecutor::new(Arc::new(gpui::ThreadedDispatcher::new()));
        futures::join!(
            run(&executor, spec, sender, Arc::new(AtomicBool::new(false))),
            reader
        )
    }

    #[test]
    #[ignore = "requires local cargo and rustc"]
    fn stable_rust_test_timing_and_repeat() -> Result<()> {
        let root = std::env::temp_dir().join(format!("ferron-timing-{}", std::process::id()));
        fs::create_dir(&root)?;
        let result = smol::block_on(async {
            fs::create_dir(root.join("src"))?;
            fs::write(
                root.join("Cargo.toml"),
                "[package]\nname='timing'\nversion='1.0.0'\nedition='2024'\n",
            )?;
            fs::write(
                root.join("src/lib.rs"),
                "#[test] fn good() {}\n#[test] fn slow(){std::thread::sleep(std::time::Duration::from_millis(100));assert!(false);}",
            )?;
            for repeat in [false, true] {
                let (result, lines) = collect(
                    &root,
                    System::Cargo,
                    Mode::Test,
                    if repeat { vec!["slow".into()] } else { vec![] },
                )
                .await;
                let cases = lines
                    .iter()
                    .filter_map(|line| super::super::model::test_result(line))
                    .collect::<Vec<_>>();
                ensure!(
                    result.is_err()
                        && cases.iter().any(|(name, failed, duration)| *name == "slow"
                            && *failed
                            && duration
                                .and_then(|time| time.strip_suffix('s')?.parse::<f64>().ok())
                                .is_some_and(|seconds| seconds >= 0.05))
                        && cases.iter().any(|(name, _, _)| *name == "good") != repeat,
                    "{}",
                    lines.join("\n")
                );
            }
            anyhow::Ok(())
        });
        fs::remove_dir_all(root)?;
        result
    }

    #[test]
    #[ignore = "requires local Maven, Gradle and cached JUnit dependencies"]
    fn jvm_build_and_repeat_failed() -> Result<()> {
        let directory = std::env::temp_dir().join(format!("ferron-junit-{}", std::process::id()));
        fs::create_dir(&directory)?;
        let result = smol::block_on(async {
            let maven = directory.join("maven");
            let gradle = directory.join("gradle");
            for root in [&maven, &gradle] {
                fs::create_dir_all(root.join("src/test/java"))?;
                fs::write(
                    root.join("src/test/java/ExampleTest.java"),
                    r#"
                    import org.junit.jupiter.api.Test;
                    import org.junit.jupiter.params.ParameterizedTest;
                    import org.junit.jupiter.params.provider.ValueSource;
                    public class ExampleTest {
                        @Test void good() {}
                        @ParameterizedTest(name="case {index}: {0}") @ValueSource(ints={1,2})
                        void values(int value) { if (value==2) failInHelper(); }
                        void failInHelper() { throw new AssertionError("second"); }
                        @Test void bad() { throw new AssertionError("intentional"); }
                    }"#,
                )?;
            }
            fs::create_dir(maven.join(".mvn"))?;
            fs::write(maven.join(".mvn/maven.config"), "-o\n")?;
            fs::write(
                maven.join("parent.xml"),
                r#"<project><modelVersion>4.0.0</modelVersion><groupId>local</groupId><artifactId>parent</artifactId><version>1</version><packaging>pom</packaging>
              <properties><junit.version>5.9.2</junit.version></properties>
              <dependencyManagement><dependencies><dependency><groupId>org.junit</groupId><artifactId>junit-bom</artifactId><version>${junit.version}</version><scope>import</scope><type>pom</type></dependency></dependencies></dependencyManagement></project>"#,
            )?;
            fs::write(
                maven.join("pom.xml"),
                r#"<project><modelVersion>4.0.0</modelVersion><parent><groupId>local</groupId><artifactId>parent</artifactId><version>1</version><relativePath>parent.xml</relativePath></parent><artifactId>example</artifactId>
              <properties><maven.compiler.release>17</maven.compiler.release></properties>
              <dependencies><dependency><groupId>org.junit.jupiter</groupId><artifactId>junit-jupiter</artifactId><scope>test</scope></dependency></dependencies>
              <build><plugins>
              <plugin><artifactId>maven-compiler-plugin</artifactId><version>3.14.0</version></plugin>
              <plugin><artifactId>maven-resources-plugin</artifactId><version>3.3.1</version></plugin>
              <plugin><artifactId>maven-jar-plugin</artifactId><version>3.4.2</version></plugin>
              <plugin><artifactId>maven-surefire-plugin</artifactId><version>3.5.6</version></plugin>
              </plugins></build></project>"#,
            )?;
            fs::create_dir(gradle.join("gradle"))?;
            fs::write(
                gradle.join("gradle/libs.versions.toml"),
                r#"[versions]
junit="5.13.4"
[libraries]
jupiter={group="org.junit.jupiter",name="junit-jupiter",version.ref="junit"}
"#,
            )?;
            fs::write(gradle.join("settings.gradle"), "rootProject.name='example'")?;
            fs::write(
                gradle.join("build.gradle"),
                r#"
                plugins { id 'java' }
                repositories { mavenCentral() }
                dependencies {
                    testImplementation libs.jupiter
                    testImplementation 'org.junit.jupiter:junit-jupiter-api:5.9.2'
                    testRuntimeOnly 'org.junit.platform:junit-platform-launcher'
                }
                test { useJUnitPlatform() }
            "#,
            )?;
            let (left, right) = futures::join!(
                collect(&maven, System::Maven, Mode::Build, vec![]),
                collect(&gradle, System::Gradle, Mode::Build, vec![])
            );
            for (root, system, (result, lines)) in [
                (&maven, System::Maven, left),
                (&gradle, System::Gradle, right),
            ] {
                result.with_context(|| lines.join("\n"))?;
                let (tree, output) = collect(root, system, Mode::Tree, vec![]).await;
                tree.with_context(|| output.join("\n"))?;
                let (declared, resolved) = if system == System::Maven {
                    (
                        "BOM  org.junit:junit-bom:5.9.2",
                        "junit-jupiter-api:jar:5.9.2",
                    )
                } else {
                    (
                        "libs.jupiter  org.junit.jupiter:junit-jupiter  5.13.4",
                        "junit-jupiter-api:5.13.4",
                    )
                };
                ensure!(
                    output.iter().any(|line| line == declared)
                        && output
                            .iter()
                            .any(|line| super::super::model::dependency(line).is_some_and(
                                |(depth, label)| depth > 0 && label.contains(resolved)
                            )),
                    "Missing resolved dependency: {}",
                    output.join("\n")
                );
                if system == System::Gradle {
                    ensure!(
                        output
                            .iter()
                            .any(|line| line.contains("junit-jupiter-api:5.9.2 -> 5.13.4"))
                            && output.iter().any(|line| line.contains("(*)")
                                && super::super::model::dependency(line).is_some()),
                        "{}",
                        output.join("\n")
                    );
                }
                let broken = root.join("src/main/java/Broken.java");
                fs::create_dir_all(broken.parent().context("source directory")?)?;
                fs::write(&broken, "class Broken {\n int x = missing;\n}")?;
                let (failure, diagnostics) = collect(root, system, Mode::Build, vec![]).await;
                fs::remove_file(broken)?;
                ensure!(
                    failure.is_err()
                        && diagnostics
                            .iter()
                            .any(|line| super::super::model::location(line, root)
                                .is_some_and(|location| location.file
                                    == "src/main/java/Broken.java"
                                    && location.row == 1)),
                    "{}",
                    diagnostics.join("\n")
                );
                let mut selected = Vec::new();
                for repeat in [false, true] {
                    let (result, lines) =
                        collect(root, system, Mode::Test, std::mem::take(&mut selected)).await;
                    for line in &lines {
                        if let Some((display, true, _)) = super::super::model::test_result(line) {
                            let selector = super::super::model::failed_selector(system, display)
                                .context("Missing JVM method")?;
                            if !selected.contains(&selector) {
                                selected.push(selector);
                            }
                        }
                    }
                    selected.sort();
                    ensure!(
                        selected == ["ExampleTest#bad", "ExampleTest#values"],
                        "{}",
                        lines.join("\n")
                    );
                    ensure!(
                        result.is_err()
                            && lines.iter().any(|line| line
                                .strip_prefix("test ")
                                .and_then(|line| line.strip_suffix(" ... FAILED"))
                                .and_then(|display| super::super::model::failed_selector(
                                    system, display
                                ))
                                .as_deref()
                                == Some("ExampleTest#values"))
                            && lines
                                .iter()
                                .any(|line| line == "test ExampleTest#bad ... FAILED")
                            && lines
                                .iter()
                                .any(|line| line == "test ExampleTest#good ... ok")
                                != repeat,
                        "{system:?} repeat={repeat}: {}",
                        lines.join("\n")
                    );
                }
            }
            anyhow::Ok(())
        });
        fs::remove_dir_all(directory)?;
        result
    }
}
