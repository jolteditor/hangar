//! The names that administrators gave images for bays, and the logins for the registries that have these.

use std::collections::HashMap;
use std::path::PathBuf;

use anyhow::Context as _;
use base64::Engine as _;
use base64::prelude::BASE64_STANDARD;
use hangar_link::host::Login;
use hangar_types::{TEMPLATES, Template};
use serde::Deserialize;

use crate::db::Db;
use crate::error::{Result, refuse};
use crate::record::{Actor, note};

pub struct Templates {
    db: Db,
    /// The file with logins, as Docker has them.
    registries: Option<PathBuf>,
    /// Whether people can use only what an administrator named.
    only_named: bool,
}

/// What a bay is made from.
#[derive(Clone)]
pub struct Source {
    /// What its owner calls it.
    pub name: String,
    /// What hosts are told: an image, or a template of Hangar's own.
    pub image: String,
    pub login: Option<Login>,
}

impl Templates {
    pub fn open(db: Db, registries: Option<PathBuf>, only_named: bool) -> Result<Self> {
        let templates = Self { db, registries, only_named };
        // Tells of a mistake in the file now, rather than to the first person who needs it.
        templates.login("")?;
        Ok(templates)
    }

    pub fn has_only_named(&self) -> bool {
        self.only_named
    }

    /// Those that people can use, by name.
    pub async fn list(&self) -> Result<Vec<Template>> {
        let mut tx = self.db.begin().await?;
        let named: Vec<(String, String)> = sqlx::query_as("select name, image from templates").fetch_all(&mut *tx).await?;
        let mut all: Vec<_> = named.into_iter().map(|(name, image)| Template { name, image: Some(image) }).collect();
        if !self.only_named {
            for name in TEMPLATES {
                if all.iter().all(|other| other.name != name) {
                    all.push(Template { name: name.into(), image: None });
                }
            }
        }
        all.sort_by(|one, other| one.name.cmp(&other.name));
        Ok(all)
    }

    /// What someone means by a name, which may also be that of an image.
    pub async fn find(&self, name: &str) -> Result<Source> {
        let mut tx = self.db.begin().await?;
        let found: Option<(String,)> =
            sqlx::query_as("select image from templates where name = $1").bind(name).fetch_optional(&mut *tx).await?;
        let Some((image,)) = found else {
            if self.only_named {
                refuse!(FORBIDDEN, "This server has no template {name}. `hangar template list` lists those that it has");
            }
            // Without a login, as people may not be allowed all that the server is.
            return Ok(Source { name: name.into(), image: name.into(), login: None });
        };
        let login = self.login(&image)?;
        Ok(Source { name: name.into(), image, login })
    }

    /// Bays that were made from the name before get the new image when they are rebuilt.
    pub async fn set(&self, by: &Actor, name: &str, image: &str) -> Result<()> {
        let is_plain = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"._-".contains(&byte);
        if name.is_empty() || name.len() > 40 || !name.as_bytes()[0].is_ascii_alphanumeric() || !name.bytes().all(is_plain) {
            refuse!(
                BAD_REQUEST,
                "A template's name has up to 40 small letters, digits, '.', '_' and '-', and starts with one of the first two"
            );
        }
        if image.is_empty() || image.len() > 500 || !image.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"._:/@-".contains(&byte)) {
            refuse!(BAD_REQUEST, "This is no name of an image");
        }
        let mut tx = self.db.begin().await?;
        sqlx::query("insert into templates (name, image) values ($1, $2) on conflict (name) do update set image = $2")
            .bind(name)
            .bind(image)
            .execute(&mut *tx)
            .await?;
        note(&mut tx, by, "template.set", name, image).await?;
        Ok(tx.commit().await?)
    }

    /// Bays that were made from it stay, and are from its image now. Otherwise their next rebuild would look for an image with that name.
    pub async fn remove(&self, by: &Actor, name: &str) -> Result<()> {
        let mut tx = self.db.begin().await?;
        let removed: Option<(String,)> =
            sqlx::query_as("delete from templates where name = $1 returning image").bind(name).fetch_optional(&mut *tx).await?;
        let Some((image,)) = removed else { refuse!(NOT_FOUND, "There is no template named {name}") };
        sqlx::query("update bays set template = $1 where template = $2").bind(&image).bind(name).execute(&mut *tx).await?;
        note(&mut tx, by, "template.remove", name, &image).await?;
        Ok(tx.commit().await?)
    }

    /// The login for the registry with this image. The file may have changed since the server started, as some logins last only for hours.
    fn login(&self, image: &str) -> Result<Option<Login>> {
        #[derive(Deserialize)]
        struct File {
            auths: HashMap<String, Entry>,
        }
        #[derive(Deserialize)]
        struct Entry {
            auth: Option<String>,
            username: Option<String>,
            password: Option<String>,
        }
        let Some(path) = &self.registries else { return Ok(None) };
        let failed = || format!("Couldn't read the logins for registries in {}", path.display());
        let text = std::fs::read(path).with_context(failed)?;
        let File { auths } = serde_json::from_slice(&text).with_context(failed)?;
        let image = whole_name(image);
        let fits = |place: &str| image.strip_prefix(place).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'));
        // They may be for a part of a registry only.
        let entries = auths.iter().map(|(place, entry)| (plain_place(place), entry)).filter(|(place, _)| fits(place));
        let Some((place, entry)) = entries.max_by_key(|(place, _)| place.len()) else { return Ok(None) };
        let login = match entry {
            Entry { username: Some(name), password: Some(password), .. } => Some((name.clone(), password.clone())),
            Entry { auth: Some(auth), .. } => {
                let text = BASE64_STANDARD.decode(auth.trim()).ok().and_then(|bytes| String::from_utf8(bytes).ok());
                text.and_then(|text| text.split_once(':').map(|(name, password)| (name.to_owned(), password.to_owned())))
            }
            _ => None,
        };
        let (name, password) = login.with_context(|| format!("The login for {place} in {} can't be read", path.display()))?;
        Ok(Some(Login { name, password }))
    }
}

/// The image's name with its registry, and without its version.
fn whole_name(image: &str) -> String {
    let image = image.split('@').next().unwrap_or_default();
    // A colon before the last slash is that of a port.
    let name = image.rsplit_once(':').filter(|(_, tag)| !tag.contains('/')).map_or(image, |(name, _)| name);
    match name.split_once('/') {
        Some((first, _)) if first.contains(['.', ':']) || first == "localhost" => name.to_owned(),
        Some(_) => format!("docker.io/{name}"),
        None => format!("docker.io/library/{name}"),
    }
}

/// Docker writes some registries as addresses, such as `https://index.docker.io/v1/`.
fn plain_place(place: &str) -> String {
    let place = place.trim_start_matches("https://").trim_start_matches("http://").trim_end_matches('/');
    let place = place.trim_end_matches("/v1").trim_end_matches("/v2");
    if place == "index.docker.io" { "docker.io".into() } else { place.to_owned() }
}
