//! What a box's system is made from: an OCI image that can start systemd.

use anyhow::{Context as _, Result};
use sha2::{Digest, Sha256};

use crate::{Progress, docker};

/// Hangar's own, by name. They are built where they are used.
const BUILT_IN: [(&str, &str); 2] =
    [("ubuntu", include_str!("../../../templates/ubuntu.Dockerfile")), ("rocky", include_str!("../../../templates/rocky.Dockerfile"))];

/// Docker's name for the template's image, which it has afterwards.
pub fn image(template: &str, progress: Progress) -> Result<String> {
    let Some((name, dockerfile)) = BUILT_IN.iter().find(|(name, _)| *name == template) else {
        if !docker::succeeds(["image", "inspect", template])? {
            progress(&format!("Downloading {template}"));
            docker::run(["pull", "--quiet", template])?;
        }
        return Ok(template.to_owned());
    };
    let hash: String = Sha256::digest(dockerfile).iter().take(6).map(|byte| format!("{byte:02x}")).collect();
    let image = format!("hangar/template-{name}:{hash}");
    if !docker::succeeds(["image", "inspect", &image])? {
        progress(&format!("Preparing the {name} template. This takes a minute, the first time"));
        let built = docker::run_with_input(["build", "--quiet", "--tag", &image, "-"], dockerfile.as_bytes());
        // Of several that build it at the same time, Docker lets one name it.
        if built.is_err() && !docker::succeeds(["image", "inspect", &image])? {
            built.with_context(|| format!("Couldn't build the {name} template"))?;
        }
    }
    Ok(image)
}
