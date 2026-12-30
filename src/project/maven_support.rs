//! The parts of Maven's model building that surround the POM itself: version
//! order and ranges, profile activation, and `settings.xml`.

use super::download::Repository;
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

// ── Versions ────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
enum Part {
    Number(u128),
    Text(String),
}

fn parts(version: &str) -> Vec<Part> {
    let mut out = Vec::new();
    let mut current = String::new();
    let flush = |current: &mut String, out: &mut Vec<Part>| {
        if current.is_empty() {
            return;
        }
        let text = std::mem::take(current);
        out.push(match text.parse() {
            Ok(number) => Part::Number(number),
            Err(_) => Part::Text(text),
        });
    };
    for c in version.to_ascii_lowercase().chars() {
        if matches!(c, '.' | '-' | '_' | '+') {
            flush(&mut current, &mut out);
            continue;
        }
        if current.chars().next_back().is_some_and(|last| last.is_ascii_digit() != c.is_ascii_digit()) {
            flush(&mut current, &mut out);
        }
        current.push(c);
    }
    flush(&mut current, &mut out);
    out
}

/// `ComparableVersion.StringItem`: the rank of a qualifier; a release is 5.
fn qualifier(text: &str) -> (u8, &str) {
    match text {
        "alpha" | "a" => (0, ""),
        "beta" | "b" => (1, ""),
        "milestone" | "m" => (2, ""),
        "rc" | "cr" => (3, ""),
        "snapshot" => (4, ""),
        "" | "ga" | "final" | "release" => (5, ""),
        "sp" => (6, ""),
        other => (7, other),
    }
}

/// Maven's version order.
pub fn compare_versions(a: &str, b: &str) -> Ordering {
    let (a, b) = (parts(a), parts(b));
    for i in 0..a.len().max(b.len()) {
        let order = match (a.get(i), b.get(i)) {
            (Some(Part::Number(x)), Some(Part::Number(y))) => x.cmp(y),
            (Some(Part::Text(x)), Some(Part::Text(y))) => qualifier(x).cmp(&qualifier(y)),
            (Some(Part::Number(_)), Some(Part::Text(_))) => Ordering::Greater,
            (Some(Part::Text(_)), Some(Part::Number(_))) => Ordering::Less,
            (Some(Part::Number(x)), None) => x.cmp(&0),
            (None, Some(Part::Number(y))) => 0.cmp(y),
            (Some(Part::Text(x)), None) => qualifier(x).cmp(&qualifier("")),
            (None, Some(Part::Text(y))) => qualifier("").cmp(&qualifier(y)),
            (None, None) => Ordering::Equal,
        };
        if order != Ordering::Equal {
            return order;
        }
    }
    Ordering::Equal
}

pub fn is_range(version: &str) -> bool {
    version.starts_with('[') || version.starts_with('(')
}

/// Whether `version` lies in a version range such as `[1.0,2.0),[3.0,)`.
pub fn in_range(range: &str, version: &str) -> bool {
    let mut rest = range.trim();
    while is_range(rest) {
        let Some(end) = rest.find([')', ']']) else { return false };
        let body = &rest[1..end];
        let (low_inclusive, high_inclusive) = (rest.starts_with('['), rest[end..].starts_with(']'));
        let matches = match body.split_once(',') {
            None => compare_versions(version, body.trim()) == Ordering::Equal,
            Some((low, high)) => {
                let (low, high) = (low.trim(), high.trim());
                let above = low.is_empty() || match compare_versions(version, low) {
                    Ordering::Greater => true,
                    Ordering::Equal => low_inclusive,
                    Ordering::Less => false,
                };
                let below = high.is_empty() || match compare_versions(version, high) {
                    Ordering::Less => true,
                    Ordering::Equal => high_inclusive,
                    Ordering::Greater => false,
                };
                above && below
            }
        };
        if matches {
            return true;
        }
        rest = rest[end + 1..].trim_start().trim_start_matches(',').trim_start();
    }
    false
}

// ── Profile activation ──────────────────────────────────────────────────────

/// `<activation>` of a profile.
#[derive(Debug, Clone, Default)]
pub struct Activation {
    pub by_default: bool,
    pub jdk: Option<String>,
    /// `<os>`: name, family, arch and version conditions.
    pub os: Vec<(String, String)>,
    pub property: Option<(String, Option<String>)>,
    pub file_exists: Option<String>,
    pub file_missing: Option<String>,
}

/// A system property Maven sees (`env.*` and the common JVM ones).
pub fn system_property(name: &str, jdk: Option<&str>) -> Option<String> {
    if let Some(variable) = name.strip_prefix("env.") {
        return std::env::var(variable).ok();
    }
    match name {
        "java.version" | "java.specification.version" => jdk.map(str::to_owned),
        "user.home" => super::eclipse::dirs_home().map(|home| home.to_string_lossy().into_owned()),
        "user.name" => std::env::var("USER").ok(),
        "file.separator" => Some(std::path::MAIN_SEPARATOR.to_string()),
        "os.name" => Some(os_name().to_owned()),
        "os.arch" => Some(os_arch().to_owned()),
        _ => None,
    }
}

fn os_name() -> &'static str {
    match std::env::consts::OS {
        "macos" => "Mac OS X",
        "windows" => "Windows",
        "linux" => "Linux",
        other => other,
    }
}

fn os_arch() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" if cfg!(target_os = "macos") => "x86_64",
        "x86_64" => "amd64",
        other => other,
    }
}

fn negated(value: &str) -> (bool, &str) {
    match value.strip_prefix('!') {
        Some(value) => (true, value),
        None => (false, value),
    }
}

impl Activation {
    /// Whether the conditions hold: all given ones must; `activeByDefault`
    /// is the caller's, as it depends on the other profiles.
    pub fn holds(&self, dir: &Path, jdk: Option<&str>, properties: &BTreeMap<String, String>) -> bool {
        let mut conditions = Vec::new();
        if let Some(condition) = &self.jdk {
            conditions.push(jdk.is_some_and(|jdk| {
                if is_range(condition) {
                    return in_range(condition, jdk);
                }
                let (not, prefix) = negated(condition);
                jdk.starts_with(prefix) != not
            }));
        }
        for (key, value) in &self.os {
            let (not, value) = negated(value);
            let value = value.to_ascii_lowercase();
            let matches = match key.as_str() {
                "name" => os_name().to_ascii_lowercase() == value,
                "arch" => os_arch() == value,
                "family" => match value.as_str() {
                    "unix" => cfg!(unix),
                    "windows" => cfg!(windows),
                    "mac" => cfg!(target_os = "macos"),
                    other => os_name().to_ascii_lowercase().contains(other),
                },
                _ => false,
            };
            conditions.push(matches != not);
        }
        if let Some((name, expected)) = &self.property {
            let (absent, name) = negated(name);
            let actual = system_property(name, jdk);
            conditions.push(match expected.as_deref().filter(|value| !value.is_empty()) {
                Some(expected) => {
                    let (not, expected) = negated(expected);
                    (actual.as_deref() == Some(expected)) != not
                }
                None => actual.is_some_and(|value| !value.is_empty()) != absent,
            });
        }
        let file = |path: &str| dir.join(super::maven::interpolate(path, properties)).exists();
        if let Some(path) = &self.file_exists {
            conditions.push(file(path));
        }
        if let Some(path) = &self.file_missing {
            conditions.push(!file(path));
        }
        !conditions.is_empty() && conditions.iter().all(|holds| *holds)
    }
}

// ── settings.xml ────────────────────────────────────────────────────────────

/// A repository with the release/snapshot policy and credentials it is used with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Remote {
    pub repository: Repository,
    pub releases: bool,
    pub snapshots: bool,
    pub authorization: Option<String>,
}

impl Remote {
    pub fn new(repository: Repository) -> Self {
        Self { repository, releases: true, snapshots: true, authorization: None }
    }
    pub fn serves(&self, version: &str) -> bool {
        if version.ends_with("-SNAPSHOT") { self.snapshots } else { self.releases }
    }
}

#[derive(Debug, Clone)]
struct Mirror {
    id: String,
    url: String,
    of: String,
}

/// What dependency resolution needs of the user and global `settings.xml`.
#[derive(Debug, Clone, Default)]
pub struct Settings {
    pub local_repository: Option<PathBuf>,
    pub offline: bool,
    mirrors: Vec<Mirror>,
    /// Server id to `Authorization` header.
    servers: BTreeMap<String, String>,
    pub active_profiles: Vec<String>,
    pub repositories: Vec<Remote>,
    pub properties: BTreeMap<String, String>,
}

fn text(node: roxmltree::Node, tag: &str) -> Option<String> {
    node.children().find(|n| n.has_tag_name(tag)).and_then(|n| n.text()).map(|t| t.trim().to_owned())
}

fn items<'a>(node: roxmltree::Node<'a, 'a>, list: &'a str, item: &'a str) -> impl Iterator<Item = roxmltree::Node<'a, 'a>> {
    node.children().filter(move |n| n.has_tag_name(list))
        .flat_map(move |n| n.children().filter(move |c| c.has_tag_name(item)))
}

/// The `<repositories>` of a POM, a profile or a settings profile.
pub fn repositories(node: roxmltree::Node) -> Vec<Remote> {
    let mut out = Vec::new();
    for list in node.children().filter(|n| n.has_tag_name("repositories")) {
        for repository in list.children().filter(|n| n.has_tag_name("repository")) {
            let (Some(id), Some(url)) = (text(repository, "id"), text(repository, "url")) else { continue };
            let enabled = |policy: &str| repository.children().find(|n| n.has_tag_name(policy))
                .and_then(|n| text(n, "enabled")).is_none_or(|enabled| enabled != "false");
            out.push(Remote {
                repository: Repository { id, url },
                releases: enabled("releases"),
                snapshots: enabled("snapshots"),
                authorization: None,
            });
        }
    }
    out
}

pub fn activation(profile: roxmltree::Node) -> Option<Activation> {
    let node = profile.children().find(|n| n.has_tag_name("activation"))?;
    let child = |tag: &str| node.children().find(|n| n.has_tag_name(tag));
    Some(Activation {
        by_default: text(node, "activeByDefault").as_deref() == Some("true"),
        jdk: text(node, "jdk"),
        os: child("os").map(|os| os.children().filter(|n| n.is_element())
            .filter_map(|n| Some((n.tag_name().name().to_owned(), n.text()?.trim().to_owned()))).collect())
            .unwrap_or_default(),
        property: child("property").and_then(|p| Some((text(p, "name")?, text(p, "value")))),
        file_exists: child("file").and_then(|f| text(f, "exists")),
        file_missing: child("file").and_then(|f| text(f, "missing")),
    })
}

/// `${env.X}` and `${user.home}` in `settings.xml`.
fn expand(value: &str) -> String {
    static VARIABLE: once_cell::sync::Lazy<regex::Regex> =
        once_cell::sync::Lazy::new(|| regex::Regex::new(r"\$\{([^}]+)\}").unwrap());
    VARIABLE.replace_all(value, |c: &regex::Captures| {
        system_property(&c[1], None).unwrap_or_else(|| c[0].to_owned())
    }).into_owned()
}

impl Settings {
    /// The user settings, completed by the global ones.
    pub fn load(user: Option<&Path>, global: Option<&Path>, jdk: Option<&str>) -> Self {
        let default = super::eclipse::dirs_home().map(|home| home.join(".m2/settings.xml"));
        let mut settings = Self::default();
        for path in [user.map(Path::to_path_buf).or(default), global.map(Path::to_path_buf)].into_iter().flatten() {
            if let Ok(xml) = std::fs::read_to_string(&path) {
                settings.add(&xml, path.parent().unwrap_or(Path::new("")), jdk);
            }
        }
        settings
    }

    fn add(&mut self, xml: &str, dir: &Path, jdk: Option<&str>) {
        let Ok(doc) = roxmltree::Document::parse(xml) else { return };
        let root = doc.root_element();
        if self.local_repository.is_none() {
            self.local_repository = text(root, "localRepository").map(|p| expand(&p))
                .filter(|p| !p.is_empty()).map(PathBuf::from);
        }
        self.offline |= text(root, "offline").as_deref() == Some("true");
        for mirror in items(root, "mirrors", "mirror") {
            if let (Some(url), Some(of)) = (text(mirror, "url"), text(mirror, "mirrorOf")) {
                self.mirrors.push(Mirror { id: text(mirror, "id").unwrap_or_default(), url: expand(&url), of });
            }
        }
        for server in items(root, "servers", "server") {
            let (Some(id), Some(user), Some(password)) =
                (text(server, "id"), text(server, "username"), text(server, "password")) else { continue };
            // A `{…}` password is encrypted with the user's master password.
            if password.starts_with('{') && password.ends_with('}') {
                tracing::warn!("settings.xml: the encrypted password of server '{id}' is not supported");
                continue;
            }
            let credentials = format!("{}:{}", expand(&user), expand(&password));
            self.servers.entry(id).or_insert_with(|| format!("Basic {}", base64(credentials.as_bytes())));
        }
        let active: Vec<String> = root.children().filter(|n| n.has_tag_name("activeProfiles"))
            .flat_map(|n| n.children().filter(|c| c.has_tag_name("activeProfile")))
            .filter_map(|n| n.text().map(|t| t.trim().to_owned())).collect();
        let profiles: Vec<_> = items(root, "profiles", "profile")
            .map(|p| (text(p, "id").unwrap_or_default(), activation(p).unwrap_or_default(), p)).collect();
        let on = |id: &String, a: &Activation| active.contains(id) || a.holds(dir, jdk, &BTreeMap::new());
        let any = profiles.iter().any(|(id, a, _)| on(id, a));
        for (id, a, profile) in &profiles {
            if !on(id, a) && (any || !a.by_default) {
                continue;
            }
            for mut remote in repositories(*profile) {
                remote.repository.url = expand(&remote.repository.url);
                self.repositories.push(remote);
            }
            for property in profile.children().filter(|n| n.has_tag_name("properties"))
                .flat_map(|n| n.children().filter(|c| c.is_element())) {
                self.properties.entry(property.tag_name().name().to_owned())
                    .or_insert_with(|| property.text().unwrap_or("").trim().to_owned());
            }
        }
        self.active_profiles.extend(active);
    }

    /// `remotes` as Maven contacts them: the first of each id, through its
    /// mirror, with the credentials of the server that is contacted.
    pub fn effective(&self, remotes: impl IntoIterator<Item = Remote>) -> Vec<Remote> {
        let mut out: Vec<Remote> = Vec::new();
        let mut ids: Vec<String> = Vec::new();
        for mut remote in remotes {
            if ids.contains(&remote.repository.id) {
                continue;
            }
            ids.push(remote.repository.id.clone());
            let mirror = self.mirrors.iter().find(|m| m.of == remote.repository.id)
                .or_else(|| self.mirrors.iter().find(|m| mirrors(&m.of, &remote.repository)));
            if let Some(mirror) = mirror {
                remote.repository = Repository { id: mirror.id.clone(), url: mirror.url.clone() };
                // One mirror serves what any repository behind it does.
                if let Some(known) = out.iter_mut().find(|known| known.repository == remote.repository) {
                    known.releases |= remote.releases;
                    known.snapshots |= remote.snapshots;
                    continue;
                }
            }
            remote.authorization = self.servers.get(&remote.repository.id).cloned();
            out.push(remote);
        }
        out
    }
}

/// `DefaultMirrorSelector.matchPattern`.
fn mirrors(pattern: &str, repository: &Repository) -> bool {
    let url = url::Url::parse(&repository.url).ok();
    let external = url.as_ref().is_some_and(|url| url.scheme() != "file"
        && !matches!(url.host_str(), Some("localhost" | "127.0.0.1")));
    let mut result = false;
    for item in pattern.split(',').map(str::trim) {
        if let Some(excluded) = item.strip_prefix('!') {
            if excluded == repository.id {
                return false;
            }
        } else if item == repository.id {
            return true;
        } else if item == "*" || (item == "external:*" && external)
            || (item == "external:http:*" && external && url.as_ref().is_some_and(|url| url.scheme() == "http")) {
            result = true;
        }
    }
    result
}

fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk.iter().fold(0u32, |n, b| n << 8 | u32::from(*b)) << (8 * (3 - chunk.len()));
        for i in 0..4 {
            out.push(if i <= chunk.len() { ALPHABET[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_follow_the_order_of_maven() {
        let ordered = ["1.0-alpha-1", "1.0-beta1", "1.0-M2", "1.0-rc1", "1.0-SNAPSHOT", "1.0", "1.0-sp1", "1.0.1", "1.9", "1.10", "2"];
        for pair in ordered.windows(2) {
            assert_eq!(Ordering::Less, compare_versions(pair[0], pair[1]), "{pair:?}");
        }
        assert_eq!(Ordering::Equal, compare_versions("1.0.0", "1"));
        assert_eq!(Ordering::Equal, compare_versions("1.0.Final", "1.0"));
    }

    #[test]
    fn ranges_honor_bounds_and_unions() {
        assert!(in_range("[1.0,2.0)", "1.0") && !in_range("[1.0,2.0)", "2.0"));
        assert!(!in_range("(1.0,)", "1.0") && in_range("(1.0,)", "7"));
        assert!(in_range("[1.5]", "1.5") && !in_range("[1.5]", "1.6"));
        assert!(in_range("(,1.0],[1.2,)", "1.3") && !in_range("(,1.0],[1.2,)", "1.1"));
    }

    #[test]
    fn mirrors_replace_repositories_and_carry_their_credentials() {
        let mut settings = Settings::default();
        settings.add("<settings><mirrors><mirror><id>corp</id><url>https://corp/all</url><mirrorOf>*,!own</mirrorOf></mirror></mirrors>
            <servers><server><id>corp</id><username>u</username><password>pw</password></server></servers>
            <profiles><profile><id>p</id><repositories><repository><id>own</id><url>https://own</url></repository></repositories></profile></profiles>
            <activeProfiles><activeProfile>p</activeProfile></activeProfiles></settings>", Path::new(""), None);
        let mut remotes = settings.repositories.clone();
        remotes.push(Remote::new(super::super::download::central()));
        let effective = settings.effective(remotes);
        assert_eq!(vec![("https://own", None), ("https://corp/all", Some("Basic dTpwdw=="))],
            effective.iter().map(|r| (r.repository.url.as_str(), r.authorization.as_deref())).collect::<Vec<_>>());
    }

    #[test]
    fn activation_requires_every_condition() {
        let on = |a: Activation| a.holds(Path::new("/"), Some("21"), &BTreeMap::new());
        assert!(on(Activation { jdk: Some("[17,)".into()), ..Default::default() }));
        assert!(!on(Activation { jdk: Some("!21".into()), ..Default::default() }));
        assert!(on(Activation { property: Some(("!surely.absent".into(), None)), ..Default::default() }));
        assert!(!on(Activation { jdk: Some("21".into()), file_exists: Some("/surely/absent".into()), ..Default::default() }));
        assert!(!on(Activation::default()));
    }
}
