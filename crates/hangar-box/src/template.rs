//! What a box's system is made from: an OCI image that can start systemd.

/// Hangar's own, by name, as `Dockerfile`s.
const BUILT_IN: [(&str, &str); 2] =
    [("ubuntu", include_str!("../../../templates/ubuntu.Dockerfile")), ("rocky", include_str!("../../../templates/rocky.Dockerfile"))];

pub fn built_in(name: &str) -> Option<&'static str> {
    BUILT_IN.iter().find(|(other, _)| *other == name).map(|(_, dockerfile)| *dockerfile)
}

/// The image that a `Dockerfile` of Hangar's begins with, and the scripts that it runs in it. They use nothing else.
pub fn read(dockerfile: &str) -> (&str, Vec<String>) {
    let mut lines = dockerfile.lines();
    let mut image = "";
    let mut scripts = vec![];
    while let Some(line) = lines.next() {
        if let Some(name) = line.strip_prefix("FROM ") {
            image = name;
        } else if let Some(start) = line.strip_prefix("RUN ") {
            let mut script = start.to_owned();
            while script.ends_with('\\') {
                script.pop();
                script.push_str(lines.next().unwrap_or_default());
            }
            scripts.push(script);
        }
    }
    (image, scripts)
}

/// Shell commands that end with an error if the system that they run in can't become a box.
pub const CHECK: &str = r#"
set -e
PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
for program in /sbin/init systemd-run useradd bash curl gzip ip iptables tar; do
    command -v $program > /dev/null || { echo "The image can't start a box: it has no $program" >&2; exit 1; }
done
"#;

/// Shell commands that make a box's system of the one in the current folder. Its homes go to `/.hangar/data`.
pub const FINISH: &str = r#"
rm -f .dockerenv
cp -a home /.hangar/data/
rm -rf home
mkdir home
# So that each box gets an ID of its own.
: > etc/machine-id
: > etc/hosts
"#;

/// Shell commands that keep the image's variables, as in `NAME=value`.
pub fn keep_variables(variables: &[String]) -> String {
    let quoted = |variable: &String| format!("printf '%s\\n' '{}' >> etc/environment\n", variable.replace('\'', r"'\''"));
    variables.iter().map(quoted).collect()
}
