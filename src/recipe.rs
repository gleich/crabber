use std::{
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};

use crate::config::Invocation;

pub struct Recipe {
    pub base: PathBuf,
    pub steps: Vec<(usize, Step)>,
}

pub enum Step {
    Env(String, String),
    Run(Invocation),
    Cmd(Invocation),
}

impl Recipe {
    pub fn read(path: &Path) -> Result<Self> {
        let text = fs::read_to_string(path)
            .with_context(|| format!("reading build recipe {}", path.display()))?;
        let mut instructions = text.lines().enumerate().filter_map(|(index, line)| {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                return None;
            }
            let (keyword, value) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
            Some((index + 1, keyword.to_ascii_uppercase(), value.trim()))
        });
        let (_, keyword, base) = instructions.next().context("build recipe is empty")?;
        ensure!(
            keyword == "FROM" && !base.is_empty(),
            "build recipe must start with FROM <rootfs directory>"
        );
        let base = if base.starts_with('"') {
            serde_json::from_str::<String>(base).context("invalid quoted FROM path")?
        } else {
            base.to_owned()
        };
        ensure!(!base.is_empty(), "FROM requires a rootfs directory");
        let base = path.parent().unwrap_or(Path::new(".")).join(base);
        let steps = instructions
            .map(|(line, keyword, value)| {
                let step = parse_step(&keyword, value)
                    .with_context(|| format!("{}:{line}", path.display()))?;
                Ok((line, step))
            })
            .collect::<Result<_>>()?;
        Ok(Self { base, steps })
    }
}

fn parse_step(keyword: &str, value: &str) -> Result<Step> {
    match keyword {
        "ENV" => {
            let (key, value) = value
                .split_once(|c: char| c.is_whitespace() || c == '=')
                .context("ENV requires a variable and value")?;
            let mut chars = key.chars();
            ensure!(
                chars
                    .next()
                    .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
                    && chars.all(|c| c.is_ascii_alphanumeric() || c == '_'),
                "invalid environment variable name {key:?}"
            );
            Ok(Step::Env(key.to_owned(), value.trim_start().to_owned()))
        }
        "RUN" | "CMD" => {
            ensure!(!value.is_empty(), "{keyword} requires a command");
            let invocation = if value.starts_with('[') {
                let argv =
                    serde_json::from_str(value).context("expected a JSON array of strings")?;
                Invocation::from_argv(argv)
                    .filter(|command| !command.program.is_empty())
                    .context("expected a nonempty command")?
            } else {
                Invocation::shell(vec!["-c".to_owned(), value.to_owned()])
            };
            if keyword == "RUN" {
                Ok(Step::Run(invocation))
            } else {
                Ok(Step::Cmd(invocation))
            }
        }
        _ => bail!("unsupported build instruction {keyword}"),
    }
}
