use crate::{memory::Directory, review::transfer::RegisteredCopy};
use anyhow::{Result, ensure};
use std::path::{Component, Path, PathBuf};

#[derive(Clone, Debug)]
pub struct Repository {
    id: String,
    parent: Directory,
    root: PathBuf,
    primary: RegisteredCopy,
    checkout: Option<(PathBuf, RegisteredCopy)>,
}

impl Repository {
    pub fn capture(parent: &Path, id: &str, root: &Path, copy: Option<&Path>) -> Result<Self> {
        ensure!(
            !id.is_empty() && root.starts_with(parent),
            "Unknown repository"
        );
        let parent = Directory::capture(parent)?;
        let primary = RegisteredCopy::capture(root, root)?;
        let checkout = match copy {
            Some(path) if path != root => {
                Some((path.to_owned(), RegisteredCopy::capture(root, path)?))
            }
            _ => None,
        };
        Ok(Self {
            id: id.into(),
            parent,
            root: root.into(),
            primary,
            checkout,
        })
    }

    pub fn folder(&self, parent: &Path, id: &str, in_copy: bool) -> Result<PathBuf> {
        ensure!(
            id == self.id
                && self.parent.matches(parent)
                && self.primary.matches(&self.root, &self.root),
            "Repository changed"
        );
        let root = if in_copy {
            let Some((path, registration)) = &self.checkout else {
                anyhow::bail!("No separate worktree");
            };
            ensure!(registration.matches(&self.root, path), "Worktree changed");
            path
        } else {
            &self.root
        };
        Ok(root.to_owned())
    }
    pub fn resolve(
        &self,
        parent: &Path,
        id: &str,
        relative: &Path,
        in_copy: bool,
    ) -> Result<PathBuf> {
        let root = self.folder(parent, id, in_copy)?;
        ensure!(
            relative
                .components()
                .all(|part| matches!(part, Component::Normal(_))),
            "Invalid repository path"
        );
        let file = root.join(relative);
        ensure!(
            file.is_file() && file.canonicalize()? == file,
            "File unavailable"
        );
        Ok(file)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::symlink;

    #[test]
    fn two_repositories_same_relative_path() -> Result<()> {
        let temporary = tempfile::tempdir()?;
        let parent = temporary.path().canonicalize()?;
        let relative = Path::new("src/main.rs");
        for id in ["api", "ui"] {
            let root = parent.join(id);
            let copy = parent.join(format!("копия {id}"));
            fs::create_dir_all(root.join("src"))?;
            fs::write(root.join(relative), id)?;
            for arguments in [
                vec!["init", "-q"],
                vec!["add", "src/main.rs"],
                vec![
                    "-c",
                    "user.email=test@localhost",
                    "-c",
                    "user.name=Test",
                    "commit",
                    "-qm",
                    "base",
                ],
                vec![
                    "worktree",
                    "add",
                    "-q",
                    "--detach",
                    copy.to_str()
                        .ok_or_else(|| anyhow::anyhow!("Invalid path"))?,
                ],
            ] {
                ensure!(
                    smol::block_on(
                        smol::process::Command::new("git")
                            .current_dir(&root)
                            .args(arguments)
                            .status()
                    )?
                    .success(),
                    "Git fixture failed"
                );
            }
            let repository = Repository::capture(&parent, id, &root, Some(&copy))?;
            assert_eq!(
                fs::read_to_string(repository.resolve(&parent, id, relative, true)?)?,
                id
            );
            let other = if id == "api" { "ui" } else { "api" };
            assert!(repository.resolve(&parent, other, relative, true).is_err());
            assert_eq!(
                repository.resolve(&parent, id, relative, true)?,
                copy.join(relative)
            );
            assert_eq!(
                repository.resolve(&parent, id, relative, false)?,
                root.join(relative)
            );
            assert!(
                repository
                    .resolve(&parent, "other", relative, true)
                    .is_err()
            );
            assert!(repository.resolve(&root, id, relative, true).is_err());
            assert!(
                repository
                    .resolve(&parent, id, Path::new("../api/src/main.rs"), true)
                    .is_err()
            );
            #[cfg(unix)]
            symlink(root.join(relative), copy.join("alias"))?;
            #[cfg(windows)]
            fs::create_dir(copy.join("alias"))?;
            assert!(
                repository
                    .resolve(&parent, id, Path::new("alias"), true)
                    .is_err()
            );
            fs::rename(&copy, copy.with_extension("old"))?;
            fs::create_dir_all(copy.join("src"))?;
            fs::write(copy.join(relative), id)?;
            assert!(repository.resolve(&parent, id, relative, true).is_err());
        }
        assert!(
            Repository::capture(
                &parent,
                "api",
                &parent.join("api"),
                Some(&parent.join("ui"))
            )
            .is_err()
        );
        Ok(())
    }
}
