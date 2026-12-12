//! The stack's variables. `env-schema.txt` lists every variable a host's
//! `.env` may define, its class and when it applies; `check` holds a `.env`
//! to it before a deploy. Both environments are held to the same list, so a
//! variable added to one `.env` and not the other fails a deploy until it is
//! listed, and the differences allowed between them are the list's optional
//! entries and its conditions. Problems name variables, never their values.

use std::fmt;

use anyhow::{Context, bail};

/// Where the stack runs: MADGRADES_ENV, pinned in compose.<environment>.yml.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum Environment {
    Dev,
    Beta,
    Production,
}

impl Environment {
    /// Whether feature variables are required: in a stack visitors see.
    pub fn needs_features(self) -> bool {
        matches!(self, Self::Beta | Self::Production)
    }

    /// The file that pins this environment's images, if it has one.
    pub fn pins_file(self) -> Option<&'static str> {
        match self {
            Self::Dev => None,
            Self::Beta => Some("compose.beta.yml"),
            Self::Production => Some("compose.production.yml"),
        }
    }
}

/// How much a variable matters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    /// The stack can't work without it.
    Required,
    /// Optional in dev, required in beta and production: without it a page
    /// quietly degrades, such as the site's uptime badge reading Unknown.
    Feature,
    /// Has a default or is off on purpose; one environment may leave it out.
    Optional,
}

/// When a variable applies, from the `.env` itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum When {
    Always,
    /// The profile is in COMPOSE_PROFILES.
    Profile(String),
    /// The file is in COMPOSE_FILE.
    Layer(String),
    /// Another variable has this value.
    Equals {
        name: String,
        value: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub class: Class,
    pub when: When,
}

#[derive(Debug)]
pub struct Schema {
    entries: Vec<Entry>,
}

impl Schema {
    /// Parses `env-schema.txt`: one `NAME CLASS [WHEN]` per line, `#`
    /// comments.
    pub fn parse(text: &str) -> anyhow::Result<Self> {
        let mut entries: Vec<Entry> = Vec::new();
        for (index, line) in text.lines().enumerate() {
            let line = line.split_once('#').map_or(line, |(before, _)| before);
            let words: Vec<&str> = line.split_whitespace().collect();
            let number = index + 1;
            let (name, class, when) = match words.as_slice() {
                [] => continue,
                [name, class] => (*name, *class, None),
                [name, class, when] => (*name, *class, Some(*when)),
                _ => bail!("env-schema line {number}: expected NAME CLASS [WHEN]"),
            };
            if !is_name(name) {
                bail!("env-schema line {number}: {name:?} isn't a variable name");
            }
            let class = match class {
                "required" => Class::Required,
                "feature" => Class::Feature,
                "optional" => Class::Optional,
                other => bail!(
                    "env-schema line {number}: class {other:?} isn't required, feature or optional"
                ),
            };
            let when = match when {
                None | Some("always") => When::Always,
                Some(when) => {
                    parse_when(when).with_context(|| format!("env-schema line {number}"))?
                }
            };
            if entries.iter().any(|entry| entry.name == name) {
                bail!("env-schema line {number}: {name} is listed twice");
            }
            entries.push(Entry {
                name: name.to_owned(),
                class,
                when,
            });
        }
        Ok(Self { entries })
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }
}

fn parse_when(when: &str) -> anyhow::Result<When> {
    if let Some(profile) = when.strip_prefix("profile:") {
        return Ok(When::Profile(profile.to_owned()));
    }
    if let Some(file) = when.strip_prefix("layer:") {
        return Ok(When::Layer(file.to_owned()));
    }
    if let Some((name, value)) = when.split_once('=')
        && is_name(name)
    {
        return Ok(When::Equals {
            name: name.to_owned(),
            value: value.to_owned(),
        });
    }
    bail!("{when:?} isn't always, profile:NAME, layer:FILE or VAR=VALUE")
}

fn is_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// A `.env`'s variables. The values are kept only to decide conditions and
/// emptiness; nothing here prints them, so it has no Debug.
pub struct EnvFile {
    vars: Vec<(String, String)>,
}

impl EnvFile {
    /// Parses a `.env` as Compose reads it: `NAME=VALUE` lines, an optional
    /// `export`, quoted values, `#` comments. An error names the line by its
    /// number only, since its text may be a secret.
    pub fn parse(text: &str) -> anyhow::Result<Self> {
        let mut vars: Vec<(String, String)> = Vec::new();
        for (index, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let line = line.strip_prefix("export ").unwrap_or(line);
            let Some((name, value)) = line.split_once('=') else {
                bail!(".env line {} isn't NAME=VALUE", index + 1);
            };
            let name = name.trim();
            if !is_name(name) {
                bail!(".env line {} doesn't start with a variable name", index + 1);
            }
            let value = unquote(value.trim());
            // Compose takes the last of a name given twice.
            vars.retain(|(have, _)| have != name);
            vars.push((name.to_owned(), value));
        }
        Ok(Self { vars })
    }

    pub fn get(&self, name: &str) -> Option<&str> {
        self.vars
            .iter()
            .find(|(have, _)| have == name)
            .map(|(_, value)| value.as_str())
    }

    fn is_set(&self, name: &str) -> bool {
        self.get(name).is_some_and(|value| !value.is_empty())
    }

    fn holds(&self, when: &When) -> bool {
        let list_has = |name: &str, separator: char, item: &str| {
            self.get(name)
                .is_some_and(|list| list.split(separator).any(|have| have.trim() == item))
        };
        match when {
            When::Always => true,
            When::Profile(profile) => list_has("COMPOSE_PROFILES", ',', profile),
            When::Layer(file) => list_has("COMPOSE_FILE", ':', file),
            When::Equals { name, value } => self.get(name) == Some(value.as_str()),
        }
    }
}

/// A value without its quotes, or without a trailing ` # comment` when
/// unquoted.
fn unquote(value: &str) -> String {
    for quote in ['"', '\''] {
        if let Some(rest) = value.strip_prefix(quote)
            && let Some(end) = rest.find(quote)
        {
            return rest[..end].to_owned();
        }
    }
    value
        .split_once(" #")
        .map_or(value, |(before, _)| before)
        .trim()
        .to_owned()
}

/// What is wrong with a `.env`, by variable name only.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Problem {
    /// A required or feature variable that applies is unset or empty.
    Missing { name: String, class: Class },
    /// Defined in `.env` but not in env-schema.txt.
    Unlisted { name: String },
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing { name, class } => {
                let class = match class {
                    Class::Required => "required",
                    Class::Feature => "a feature variable",
                    Class::Optional => "optional",
                };
                write!(f, "{name} is {class} here but unset or empty")
            }
            Self::Unlisted { name } => write!(
                f,
                "{name} is in .env but not in env-schema.txt; list it there, so every environment is checked for it"
            ),
        }
    }
}

/// What `check` looks at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    /// Missing and unlisted variables.
    Everything,
    /// Only unlisted ones, for `.env.example`, whose secrets are empty.
    Names,
}

/// Every problem with `env` in `environment`.
pub fn check(
    schema: &Schema,
    env: &EnvFile,
    environment: Environment,
    scope: Scope,
) -> Vec<Problem> {
    let mut problems: Vec<Problem> = schema
        .entries()
        .iter()
        .filter(|_| scope == Scope::Everything)
        .filter(|entry| match entry.class {
            Class::Required => true,
            Class::Feature => environment.needs_features(),
            Class::Optional => false,
        })
        .filter(|entry| env.holds(&entry.when) && !env.is_set(&entry.name))
        .map(|entry| Problem::Missing {
            name: entry.name.clone(),
            class: entry.class,
        })
        .collect();
    problems.extend(
        env.vars
            .iter()
            .filter(|(name, _)| !schema.entries().iter().any(|entry| &entry.name == name))
            .map(|(name, _)| Problem::Unlisted { name: name.clone() }),
    );
    problems
}

/// Reads `schema_path` and `env_path` and fails naming every problem.
pub fn check_files(
    schema_path: &std::path::Path,
    env_path: &std::path::Path,
    environment: Environment,
    scope: Scope,
) -> anyhow::Result<()> {
    let schema = std::fs::read_to_string(schema_path)
        .with_context(|| format!("could not read {}", schema_path.display()))?;
    let env = std::fs::read_to_string(env_path)
        .with_context(|| format!("could not read {}", env_path.display()))?;
    let problems = check(
        &Schema::parse(&schema)?,
        &EnvFile::parse(&env)?,
        environment,
        scope,
    );
    if problems.is_empty() {
        return Ok(());
    }
    let list: Vec<String> = problems.iter().map(|p| format!("  - {p}")).collect();
    bail!(
        "{} doesn't meet env-schema.txt for {environment:?}:\n{}",
        env_path.display(),
        list.join("\n")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCHEMA: &str = "\
# name class when
COMPOSE_FILE required
COMPOSE_PROFILES required
MADGRADES_API_V2_CONFIG required
SITE_KEY required profile:site
UPTIME_ROBOT_API_KEY feature profile:site   # the uptime badge
MADGRADES_COOKIE_KEY required MADGRADES_API_V2_CONFIG=public
MADGRADES_EDGE_NETWORK required layer:compose.edge-network.yml
SITE_MEM_LIMIT optional
";

    fn check_env(env: &str, environment: Environment) -> Vec<Problem> {
        check(
            &Schema::parse(SCHEMA).unwrap(),
            &EnvFile::parse(env).unwrap(),
            environment,
            Scope::Everything,
        )
    }

    fn missing(name: &str, class: Class) -> Problem {
        Problem::Missing {
            name: name.to_owned(),
            class,
        }
    }

    const BETA: &str = "\
COMPOSE_FILE=compose.yml:compose.beta.yml
COMPOSE_PROFILES=site,tune-routes
MADGRADES_API_V2_CONFIG=internal
SITE_KEY=s3cret
UPTIME_ROBOT_API_KEY='u-key' # comment
";

    #[test]
    fn a_complete_env_passes() {
        assert_eq!(check_env(BETA, Environment::Beta), []);
    }

    #[test]
    fn a_missing_feature_fails_beta_and_production_only() {
        let env = BETA.replace(
            "UPTIME_ROBOT_API_KEY='u-key' # comment",
            "UPTIME_ROBOT_API_KEY=",
        );
        let want = [missing("UPTIME_ROBOT_API_KEY", Class::Feature)];
        assert_eq!(check_env(&env, Environment::Production), want);
        assert_eq!(check_env(&env, Environment::Beta), want);
        assert_eq!(check_env(&env, Environment::Dev), []);
    }

    #[test]
    fn a_missing_required_variable_fails_everywhere() {
        let env = BETA.replace("SITE_KEY=s3cret\n", "");
        assert_eq!(
            check_env(&env, Environment::Dev),
            [missing("SITE_KEY", Class::Required)]
        );
    }

    #[test]
    fn conditions_follow_profiles_layers_and_values() {
        let env = "\
COMPOSE_FILE=compose.yml:compose.production.yml:compose.edge-network.yml
COMPOSE_PROFILES=v1
MADGRADES_API_V2_CONFIG=public
";
        assert_eq!(
            check_env(env, Environment::Production),
            [
                missing("MADGRADES_COOKIE_KEY", Class::Required),
                missing("MADGRADES_EDGE_NETWORK", Class::Required),
            ]
        );
    }

    #[test]
    fn an_unlisted_variable_fails_so_both_environments_get_it() {
        let env = format!("{BETA}NEW_FEATURE_KEY=x\n");
        assert_eq!(
            check_env(&env, Environment::Dev),
            [Problem::Unlisted {
                name: "NEW_FEATURE_KEY".to_owned()
            }]
        );
    }

    #[test]
    fn problems_name_variables_never_values() {
        let env = format!(
            "{}\nSECRET_UNLISTED=hunter2\n",
            BETA.replace("SITE_KEY=s3cret", "SITE_KEY=\"\"")
        );
        let dir = std::env::temp_dir().join(format!("env-schema-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("schema"), SCHEMA).unwrap();
        std::fs::write(dir.join("env"), env).unwrap();
        let error = check_files(
            &dir.join("schema"),
            &dir.join("env"),
            Environment::Beta,
            Scope::Everything,
        )
        .unwrap_err()
        .to_string();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(error.contains("SITE_KEY is required here"), "{error}");
        assert!(error.contains("SECRET_UNLISTED is in .env"), "{error}");
        assert!(
            !error.contains("hunter2") && !error.contains("u-key"),
            "{error}"
        );
    }

    #[test]
    fn names_scope_checks_only_that_names_are_listed() {
        let env = "COMPOSE_FILE=\nSITE_KEY=\nOTHER=\n";
        assert_eq!(
            check(
                &Schema::parse(SCHEMA).unwrap(),
                &EnvFile::parse(env).unwrap(),
                Environment::Production,
                Scope::Names,
            ),
            [Problem::Unlisted {
                name: "OTHER".to_owned()
            }]
        );
    }

    #[test]
    fn a_malformed_env_line_is_named_by_number_only() {
        let error = EnvFile::parse("A=1\nhunter2\n").err().unwrap().to_string();
        assert_eq!(error, ".env line 2 isn't NAME=VALUE");
    }

    #[test]
    fn the_schema_refuses_typos() {
        assert!(Schema::parse("A requird").is_err());
        assert!(Schema::parse("A required profile").is_err());
        assert!(Schema::parse("A required\nA optional").is_err());
        assert!(Schema::parse("1A required").is_err());
    }
}
