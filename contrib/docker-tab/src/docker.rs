//! What the `docker` command prints, and the command lines the plugin runs.
//! Nothing here calls Zellij, so all of it is unit tested.

use std::collections::BTreeMap;

use serde::de::DeserializeOwned;
use serde::Deserialize;

/// One JSON object per line. The default `{{json .}}` joins all labels with commas, which can't
/// be split again safely, so the Compose labels are asked for by name.
pub const CONTAINERS_FORMAT: &str = concat!(
    r#"{"id":{{json .ID}},"name":{{json .Names}},"image":{{json .Image}},"#,
    r#""state":{{json .State}},"status":{{json .Status}},"ports":{{json .Ports}},"#,
    r#""project":{{json (.Label "com.docker.compose.project")}},"#,
    r#""service":{{json (.Label "com.docker.compose.service")}}}"#
);
pub const STATS_FORMAT: &str =
    r#"{"id":{{json .ID}},"cpu":{{json .CPUPerc}},"memory":{{json .MemUsage}}}"#;
pub const IMAGES_FORMAT: &str = concat!(
    r#"{"id":{{json .ID}},"repository":{{json .Repository}},"tag":{{json .Tag}},"#,
    r#""size":{{json .Size}},"created":{{json .CreatedSince}}}"#
);
pub const VOLUMES_FORMAT: &str = r#"{"name":{{json .Name}},"driver":{{json .Driver}}}"#;

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Container {
    pub id: String,
    pub name: String,
    pub image: String,
    pub state: String,
    pub status: String,
    pub ports: String,
    pub project: String,
    pub service: String,
}

impl Container {
    pub fn is_running(&self) -> bool {
        self.state == "running"
    }
    pub fn is_paused(&self) -> bool {
        self.state == "paused"
    }
    /// It has processes, so Docker refuses to remove it without `--force`.
    pub fn is_active(&self) -> bool {
        matches!(self.state.as_str(), "running" | "paused" | "restarting")
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Stats {
    pub id: String,
    pub cpu: String,
    /// "12.3MiB / 1.9GiB"
    pub memory: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Image {
    pub id: String,
    pub repository: String,
    pub tag: String,
    pub size: String,
    pub created: String,
}

impl Image {
    /// What to pass to `docker run`: the name people know, or the ID of an untagged image.
    pub fn reference(&self) -> String {
        if self.repository == "<none>" || self.tag == "<none>" {
            self.id.clone()
        } else {
            format!("{}:{}", self.repository, self.tag)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Volume {
    pub name: String,
    pub driver: String,
}

pub fn parse_lines<T: DeserializeOwned>(stdout: &[u8]) -> Result<Vec<T>, String> {
    String::from_utf8_lossy(stdout)
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).map_err(|e| format!("unexpected output: {}", e)))
        .collect()
}

/// "0.0.0.0:8080->80/tcp, [::]:8080->80/tcp, 443/tcp" -> "8080→80, 443"
pub fn short_ports(ports: &str) -> String {
    let mut short: Vec<String> = vec![];
    for port in ports.split(", ").filter(|p| !p.is_empty()) {
        let port = port.trim_end_matches("/tcp");
        let port = match port.split_once("->") {
            Some((host, container)) => {
                let host_port = host.rsplit(':').next().unwrap_or(host);
                format!("{}→{}", host_port, container)
            },
            None => port.to_owned(),
        };
        if !short.contains(&port) {
            short.push(port);
        }
    }
    short.join(", ")
}

/// Split what was typed into arguments, with the quoting rules of a shell but no shell: nothing
/// in it is expanded or executed.
pub fn split_args(text: &str) -> Result<Vec<String>, String> {
    let mut args = vec![];
    let mut current: Option<String> = None;
    let mut quote: Option<char> = None;
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match (c, quote) {
            (c, Some(q)) if c == q => quote = None,
            ('\\', None | Some('"')) => {
                let next = chars.next().ok_or("nothing follows the last \\")?;
                current.get_or_insert_with(String::new).push(next);
            },
            (c, Some(_)) => current.get_or_insert_with(String::new).push(c),
            ('"' | '\'', None) => {
                quote = Some(c);
                current.get_or_insert_with(String::new);
            },
            (c, None) if c.is_whitespace() => args.extend(current.take()),
            (c, None) => current.get_or_insert_with(String::new).push(c),
        }
    }
    if quote.is_some() {
        return Err("a quote is not closed".to_owned());
    }
    args.extend(current);
    Ok(args)
}

/// A line of the Containers view: a Compose project, or a container.
#[derive(Debug, Clone, PartialEq)]
pub enum Row {
    Project { name: String, ids: Vec<String> },
    Container { id: String, in_project: bool },
}

impl Row {
    /// Stays the same from one refresh to the next, so the cursor follows its row.
    pub fn key(&self) -> String {
        match self {
            Row::Project { name, .. } => format!("project:{}", name),
            Row::Container { id, .. } => id.clone(),
        }
    }
}

/// Projects first, each followed by its containers, then the containers without a project.
pub fn container_rows(containers: &[Container], filter: &str) -> Vec<Row> {
    let filter = filter.to_lowercase();
    let matches = |c: &&Container| {
        [&c.name, &c.image, &c.project, &c.state]
            .iter()
            .any(|field| field.to_lowercase().contains(&filter))
    };
    let mut projects: BTreeMap<&str, Vec<&Container>> = BTreeMap::new();
    let mut alone = vec![];
    for container in containers.iter().filter(matches) {
        if container.project.is_empty() {
            alone.push(container);
        } else {
            projects
                .entry(&container.project)
                .or_default()
                .push(container);
        }
    }
    let mut rows = vec![];
    for (name, mut members) in projects {
        members.sort_by(|a, b| a.name.cmp(&b.name));
        rows.push(Row::Project {
            name: name.to_owned(),
            ids: members.iter().map(|c| c.id.clone()).collect(),
        });
        rows.extend(members.iter().map(|c| Row::Container {
            id: c.id.clone(),
            in_project: true,
        }));
    }
    alone.sort_by(|a, b| a.name.cmp(&b.name));
    rows.extend(alone.iter().map(|c| Row::Container {
        id: c.id.clone(),
        in_project: false,
    }));
    rows
}

/// What is most useful to show of an error: Docker prints "Error response from daemon: ..." and
/// sometimes a usage hint after it.
pub fn explain_error(stderr: &str) -> String {
    let first = stderr
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("docker failed without a message");
    let lower = stderr.to_lowercase();
    if lower.contains("no such file or directory") && !lower.contains("docker.sock") {
        return "The docker command was not found on this host".to_owned();
    }
    if lower.contains("permission denied") && lower.contains("docker") {
        return "No permission to use Docker. Add your user to the docker group, then log in again"
            .to_owned();
    }
    if lower.contains("cannot connect to the docker daemon")
        || lower.contains("failed to connect to the docker api")
    {
        return "Docker is not running on this host".to_owned();
    }
    first
        .trim_start_matches("Error response from daemon: ")
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn container(id: &str, name: &str, project: &str, state: &str) -> Container {
        Container {
            id: id.to_owned(),
            name: name.to_owned(),
            image: "nginx:alpine".to_owned(),
            state: state.to_owned(),
            status: String::new(),
            ports: String::new(),
            project: project.to_owned(),
            service: String::new(),
        }
    }

    #[test]
    fn containers_are_read_one_per_line() {
        let line = r#"{"id":"ab","name":"web","image":"i","state":"running","status":"Up 2 minutes","ports":"","project":"shop","service":"web"}"#;
        let parsed: Vec<Container> = parse_lines(format!("{line}\n{line}\n").as_bytes()).unwrap();
        assert_eq!(parsed.len(), 2);
        assert!(parsed[0].is_running());
        assert_eq!(parsed[0].project, "shop");
        assert!(parse_lines::<Container>(b"template error").is_err());
        assert!(parse_lines::<Container>(b"").unwrap().is_empty());
    }

    #[test]
    fn ports_are_shortened_and_deduplicated() {
        assert_eq!(
            short_ports("0.0.0.0:8080->80/tcp, [::]:8080->80/tcp, 443/tcp, 127.0.0.1:53->53/udp"),
            "8080→80, 443, 53→53/udp"
        );
        assert_eq!(short_ports(""), "");
    }

    #[test]
    fn arguments_are_split_like_a_shell_without_running_one() {
        assert_eq!(
            split_args(r#"-e "A=b c" -v '/a b:/c' x\ y "" $(id);ls"#).unwrap(),
            ["-e", "A=b c", "-v", "/a b:/c", "x y", "", "$(id);ls"]
        );
        assert_eq!(split_args("  ").unwrap(), Vec::<String>::new());
        assert!(split_args("-e \"A=b").is_err());
        assert!(split_args("a\\").is_err());
    }

    #[test]
    fn rows_group_compose_projects_and_follow_the_filter() {
        let containers = [
            container("1", "zeta", "", "exited"),
            container("2", "shop-web", "shop", "running"),
            container("3", "shop-db", "shop", "running"),
            container("4", "alpha", "", "running"),
        ];
        let keys = |filter| -> Vec<String> {
            container_rows(&containers, filter)
                .iter()
                .map(Row::key)
                .collect()
        };
        assert_eq!(keys(""), ["project:shop", "3", "2", "4", "1"]);
        assert_eq!(keys("SHOP-w"), ["project:shop", "2"]);
        assert_eq!(keys("exited"), ["1"]);
    }

    #[test]
    fn a_filtered_project_only_targets_the_containers_shown() {
        let containers = [
            container("2", "shop-web", "shop", "running"),
            container("3", "shop-db", "shop", "running"),
        ];
        let rows = container_rows(&containers, "web");
        assert_eq!(
            rows[0],
            Row::Project {
                name: "shop".to_owned(),
                ids: vec!["2".to_owned()]
            }
        );
    }

    #[test]
    fn common_errors_say_what_to_do() {
        assert!(explain_error("No such file or directory (os error 2)").contains("not found"));
        assert!(explain_error(
            "permission denied while trying to connect to the docker API at unix:///var/run/docker.sock"
        )
        .contains("docker group"));
        assert!(explain_error("Cannot connect to the Docker daemon at unix:///var/run/docker.sock. Is the docker daemon running?").contains("not running"));
        assert_eq!(
            explain_error("Error response from daemon: conflict: in use\n\nRun 'docker --help'"),
            "conflict: in use"
        );
    }

    #[test]
    fn untagged_images_go_by_their_id() {
        let mut image = Image {
            id: "abc".to_owned(),
            repository: "nginx".to_owned(),
            tag: "alpine".to_owned(),
            size: String::new(),
            created: String::new(),
        };
        assert_eq!(image.reference(), "nginx:alpine");
        image.tag = "<none>".to_owned();
        assert_eq!(image.reference(), "abc");
    }
}
