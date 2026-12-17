//! Minimal Docker Registry HTTP API v2 client: catalog, tags, image details, delete.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

use reqwest::header::{ACCEPT, HeaderMap, WWW_AUTHENTICATE};
use reqwest::{Method, Response, StatusCode, Url};
use serde::Deserialize;

const MANIFEST_ACCEPT: &str = "application/vnd.oci.image.index.v1+json, \
    application/vnd.docker.distribution.manifest.list.v2+json, \
    application/vnd.oci.image.manifest.v1+json, \
    application/vnd.docker.distribution.manifest.v2+json";
const PAGE_SIZE: usize = 100;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("unauthorized: check the username and password ({0})")]
    Unauthorized(String),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("the registry has deletion disabled (set REGISTRY_STORAGE_DELETE_ENABLED=true)")]
    DeleteDisabled,
    #[error("{method} {url} failed with status {status}")]
    Status {
        method: Method,
        url: String,
        status: StatusCode,
    },
    #[error("could not reach the registry: {0}")]
    Network(#[from] reqwest::Error),
    #[error("{0}")]
    Invalid(String),
}

pub type Result<T> = std::result::Result<T, Error>;

/// One tag's image, resolved down to a single platform when the tag is multi-arch.
#[derive(Debug, Clone, Default)]
pub struct Image {
    /// Digest the tag points at (the index digest for multi-arch tags).
    pub digest: String,
    pub media_type: String,
    /// All platforms of a multi-arch tag; empty for single-arch.
    pub platforms: Vec<String>,
    /// Platform whose layers are shown (`os/arch[/variant]`).
    pub platform: Option<String>,
    /// Sum of the compressed layer sizes of the shown platform.
    pub size: u64,
    pub created: Option<String>,
    pub labels: BTreeMap<String, String>,
    pub layers: Vec<Layer>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Layer {
    /// Compressed size, `None` for history steps that add no layer (ENV, CMD, ...).
    pub size: Option<u64>,
    pub command: String,
}

#[derive(Clone)]
pub struct Registry {
    http: reqwest::Client,
    base: Url,
    credentials: Option<(String, String)>,
    /// Bearer tokens keyed by scope, e.g. `repository:foo:pull`.
    tokens: Arc<Mutex<HashMap<String, String>>>,
}

impl Registry {
    pub fn new(url: &str, credentials: Option<(String, String)>, insecure: bool) -> Result<Self> {
        let mut base = Url::parse(&normalize_url(url))
            .map_err(|e| Error::Invalid(format!("invalid registry URL {url:?}: {e}")))?;
        if !base.path().ends_with('/') {
            base.set_path(&format!("{}/", base.path()));
        }
        let http = reqwest::Client::builder()
            .user_agent(concat!("docker-registry-tui/", env!("CARGO_PKG_VERSION")))
            .tls_danger_accept_invalid_certs(insecure)
            .build()?;
        Ok(Self {
            http,
            base,
            credentials,
            tokens: Arc::default(),
        })
    }

    pub fn url(&self) -> &str {
        self.base.as_str().trim_end_matches('/')
    }

    pub async fn repositories(&self) -> Result<Vec<String>> {
        self.paginate("v2/_catalog", |page: Catalog| page.repositories)
            .await
    }

    pub async fn tags(&self, repo: &str) -> Result<Vec<String>> {
        let mut tags = self
            .paginate(&format!("v2/{repo}/tags/list"), |page: TagList| {
                page.tags.unwrap_or_default()
            })
            .await?;
        tags.sort();
        Ok(tags)
    }

    pub async fn image(&self, repo: &str, tag: &str) -> Result<Image> {
        let (digest, manifest) = self.manifest(repo, tag).await?;
        let mut image = Image {
            digest,
            media_type: manifest.media_type.clone().unwrap_or_default(),
            ..Image::default()
        };

        let manifest = match manifest.manifests {
            Some(children) => {
                // Attestations and other non-image entries show up as "unknown/unknown".
                let images: Vec<_> = children
                    .iter()
                    .filter(|m| m.platform.as_ref().is_some_and(|p| p.os != "unknown"))
                    .collect();
                image.platforms = images.iter().filter_map(|m| m.platform_name()).collect();
                let chosen = images
                    .iter()
                    .find(|m| m.platform_name().as_deref() == Some("linux/amd64"))
                    .or_else(|| images.first())
                    .ok_or_else(|| Error::Invalid(format!("{repo}:{tag} has no images")))?;
                image.platform = chosen.platform_name();
                self.manifest(repo, &chosen.digest).await?.1
            }
            None => manifest,
        };

        image.size = manifest.layers.iter().map(|l| l.size).sum();
        let Some(config) = &manifest.config else {
            image.layers = manifest
                .layers
                .iter()
                .map(|l| Layer {
                    size: Some(l.size),
                    command: String::new(),
                })
                .collect();
            return Ok(image);
        };

        let config: ImageConfig = self
            .get(&format!("v2/{repo}/blobs/{}", config.digest), "*/*")
            .await?
            .json()
            .await?;
        if image.platform.is_none() && !config.os.is_empty() {
            image.platform = Some(format!("{}/{}", config.os, config.architecture));
        }
        image.created = config.created;
        image.labels = config.config.and_then(|c| c.labels).unwrap_or_default();
        image.layers = pair_layers(&config.history, &manifest.layers);
        Ok(image)
    }

    /// Deletes the manifest the tag points at. Other tags on the same digest go with it.
    pub async fn delete_tag(&self, repo: &str, tag: &str) -> Result<String> {
        let response = self
            .send(
                Method::HEAD,
                &format!("v2/{repo}/manifests/{tag}"),
                MANIFEST_ACCEPT,
                &[],
            )
            .await?;
        let digest = content_digest(response.headers())
            .ok_or_else(|| Error::Invalid("registry did not return a digest".into()))?;
        let path = format!("v2/{repo}/manifests/{digest}");
        match self.send(Method::DELETE, &path, MANIFEST_ACCEPT, &[]).await {
            Err(Error::Status {
                status: StatusCode::METHOD_NOT_ALLOWED,
                ..
            }) => Err(Error::DeleteDisabled),
            other => other.map(|_| digest),
        }
    }

    async fn manifest(&self, repo: &str, reference: &str) -> Result<(String, Manifest)> {
        let response = self
            .get(&format!("v2/{repo}/manifests/{reference}"), MANIFEST_ACCEPT)
            .await?;
        let digest = content_digest(response.headers()).unwrap_or_else(|| reference.to_owned());
        Ok((digest, response.json().await?))
    }

    async fn paginate<P, F>(&self, path: &str, items: F) -> Result<Vec<String>>
    where
        P: for<'de> Deserialize<'de>,
        F: Fn(P) -> Vec<String>,
    {
        let mut all = Vec::new();
        let mut last: Option<String> = None;
        loop {
            let mut query = vec![("n", PAGE_SIZE.to_string())];
            if let Some(last) = &last {
                query.push(("last", last.clone()));
            }
            let response = self
                .send(Method::GET, path, "application/json", &query)
                .await?;
            let next = next_link_last(response.headers(), &self.base);
            let page = items(response.json().await?);
            let next = next.or_else(|| {
                (page.len() == PAGE_SIZE)
                    .then(|| page.last().cloned())
                    .flatten()
            });
            all.extend(page);
            match next {
                Some(next) if Some(&next) != last.as_ref() => last = Some(next),
                _ => return Ok(all),
            }
        }
    }

    async fn get(&self, path: &str, accept: &str) -> Result<Response> {
        self.send(Method::GET, path, accept, &[]).await
    }

    /// Sends a request, answering a Bearer challenge once if the registry asks for one.
    async fn send(
        &self,
        method: Method,
        path: &str,
        accept: &str,
        query: &[(&str, String)],
    ) -> Result<Response> {
        let url = self
            .base
            .join(path)
            .map_err(|e| Error::Invalid(format!("bad path {path:?}: {e}")))?;
        let scope = scope_for(path, &method);
        let cached = self.tokens.lock().unwrap().get(&scope).cloned();

        let request = |token: Option<&str>| {
            let mut request = self
                .http
                .request(method.clone(), url.clone())
                .header(ACCEPT, accept)
                .query(query);
            if let Some(token) = token {
                request = request.bearer_auth(token);
            } else if let Some((user, password)) = &self.credentials {
                request = request.basic_auth(user, Some(password));
            }
            request.send()
        };

        let mut response = request(cached.as_deref()).await?;
        if response.status() == StatusCode::UNAUTHORIZED {
            let challenge = response
                .headers()
                .get(WWW_AUTHENTICATE)
                .and_then(|v| v.to_str().ok())
                .and_then(Challenge::parse_bearer);
            if let Some(challenge) = challenge {
                let token = self.token(&challenge, &scope).await?;
                self.tokens.lock().unwrap().insert(scope, token.clone());
                response = request(Some(&token)).await?;
            }
        }

        let status = response.status();
        match status {
            s if s.is_success() => Ok(response),
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
                Err(Error::Unauthorized(format!("{status} for {path}")))
            }
            StatusCode::NOT_FOUND => {
                Err(Error::NotFound(path.trim_start_matches("v2/").to_owned()))
            }
            _ => Err(Error::Status {
                method,
                url: url.to_string(),
                status,
            }),
        }
    }

    async fn token(&self, challenge: &Challenge, scope: &str) -> Result<String> {
        let mut request = self.http.get(&challenge.realm);
        let mut query = Vec::new();
        if let Some(service) = &challenge.service {
            query.push(("service", service.as_str()));
        }
        query.push(("scope", challenge.scope.as_deref().unwrap_or(scope)));
        request = request.query(&query);
        if let Some((user, password)) = &self.credentials {
            request = request.basic_auth(user, Some(password));
        }
        let response = request.send().await?;
        if !response.status().is_success() {
            return Err(Error::Unauthorized(format!(
                "token request returned {}",
                response.status()
            )));
        }
        let body: TokenResponse = response.json().await?;
        body.token
            .or(body.access_token)
            .filter(|t| !t.is_empty())
            .ok_or_else(|| Error::Unauthorized("token endpoint returned no token".into()))
    }
}

/// Accepts `host:port`, defaulting to http for localhost and https elsewhere.
fn normalize_url(url: &str) -> String {
    let url = url.trim();
    if url.contains("://") {
        return url.to_owned();
    }
    let host = url.split([':', '/']).next().unwrap_or_default();
    let scheme = if matches!(host, "localhost" | "127.0.0.1" | "[::1]") {
        "http"
    } else {
        "https"
    };
    format!("{scheme}://{url}")
}

fn content_digest(headers: &HeaderMap) -> Option<String> {
    headers
        .get("docker-content-digest")?
        .to_str()
        .ok()
        .map(str::to_owned)
}

/// The `last` parameter of a `Link: <...>; rel="next"` header.
fn next_link_last(headers: &HeaderMap, base: &Url) -> Option<String> {
    let link = headers.get(reqwest::header::LINK)?.to_str().ok()?;
    link.split(',').find_map(|part| {
        let (target, params) = part.split_once(';')?;
        if !params.replace(' ', "").contains("rel=\"next\"") && !params.contains("rel=next") {
            return None;
        }
        let target = target.trim().trim_start_matches('<').trim_end_matches('>');
        let url = base.join(target).ok()?;
        url.query_pairs()
            .find(|(k, _)| k == "last")
            .map(|(_, v)| v.into_owned())
    })
}

fn scope_for(path: &str, method: &Method) -> String {
    let rest = path.trim_start_matches("v2/");
    if rest.starts_with("_catalog") {
        return "registry:catalog:*".into();
    }
    let repo = ["/tags/", "/manifests/", "/blobs/"]
        .iter()
        .find_map(|marker| rest.find(marker).map(|i| &rest[..i]))
        .unwrap_or(rest);
    let action = if *method == Method::DELETE {
        "pull,push,delete"
    } else {
        "pull"
    };
    format!("repository:{repo}:{action}")
}

/// Pairs image config history with manifest layers: every non-empty step owns the next layer.
fn pair_layers(history: &[History], layers: &[Descriptor]) -> Vec<Layer> {
    let mut sizes = layers.iter().map(|l| l.size);
    history
        .iter()
        .map(|step| Layer {
            size: if step.empty_layer { None } else { sizes.next() },
            command: clean_command(step.created_by.as_deref().unwrap_or_default()),
        })
        .collect()
}

/// Trims builder noise from a history line; keeps the command itself as written.
pub fn clean_command(raw: &str) -> String {
    let mut command = raw.trim();
    for prefix in ["/bin/sh -c #(nop) ", "/bin/sh -c "] {
        if let Some(rest) = command.strip_prefix(prefix) {
            command = rest.trim();
            if prefix.ends_with("#(nop) ") {
                break;
            }
            return format!("RUN {}", collapse(command.trim_end_matches("# buildkit")));
        }
    }
    collapse(command.trim_end_matches("# buildkit"))
}

fn collapse(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

struct Challenge {
    realm: String,
    service: Option<String>,
    scope: Option<String>,
}

impl Challenge {
    fn parse_bearer(header: &str) -> Option<Self> {
        let (scheme, params) = header.trim().split_once(' ')?;
        if !scheme.eq_ignore_ascii_case("bearer") {
            return None;
        }
        let mut realm = None;
        let mut service = None;
        let mut scope = None;
        // Values are quoted and a scope may itself contain commas, so split on `",`.
        for item in params.split("\",") {
            let Some((key, value)) = item.split_once('=') else {
                continue;
            };
            let value = value.trim().trim_matches('"').to_owned();
            match key.trim().to_ascii_lowercase().as_str() {
                "realm" => realm = Some(value),
                "service" => service = Some(value),
                "scope" => scope = Some(value),
                _ => {}
            }
        }
        Some(Self {
            realm: realm?,
            service,
            scope,
        })
    }
}

#[derive(Deserialize)]
struct Catalog {
    #[serde(default)]
    repositories: Vec<String>,
}

#[derive(Deserialize)]
struct TagList {
    tags: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct TokenResponse {
    token: Option<String>,
    access_token: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Manifest {
    media_type: Option<String>,
    config: Option<Descriptor>,
    #[serde(default)]
    layers: Vec<Descriptor>,
    manifests: Option<Vec<Descriptor>>,
}

#[derive(Deserialize)]
struct Descriptor {
    digest: String,
    #[serde(default)]
    size: u64,
    platform: Option<Platform>,
}

impl Descriptor {
    fn platform_name(&self) -> Option<String> {
        let p = self.platform.as_ref()?;
        Some(match &p.variant {
            Some(variant) => format!("{}/{}/{variant}", p.os, p.architecture),
            None => format!("{}/{}", p.os, p.architecture),
        })
    }
}

#[derive(Deserialize)]
struct Platform {
    #[serde(default)]
    os: String,
    #[serde(default)]
    architecture: String,
    variant: Option<String>,
}

#[derive(Deserialize)]
struct ImageConfig {
    created: Option<String>,
    #[serde(default)]
    os: String,
    #[serde(default)]
    architecture: String,
    config: Option<ContainerConfig>,
    #[serde(default)]
    history: Vec<History>,
}

#[derive(Deserialize)]
struct ContainerConfig {
    #[serde(rename = "Labels")]
    labels: Option<BTreeMap<String, String>>,
}

#[derive(Deserialize)]
struct History {
    created_by: Option<String>,
    #[serde(default)]
    empty_layer: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use wiremock::matchers::{header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const OCI_INDEX: &str = "application/vnd.oci.image.index.v1+json";
    const OCI_MANIFEST: &str = "application/vnd.oci.image.manifest.v1+json";

    fn registry(server: &MockServer) -> Registry {
        Registry::new(&server.uri(), None, false).unwrap()
    }

    fn manifest_response(digest: &str, body: serde_json::Value) -> ResponseTemplate {
        ResponseTemplate::new(200)
            .insert_header("Docker-Content-Digest", digest)
            .insert_header("Content-Type", body["mediaType"].as_str().unwrap())
            .set_body_json(body)
    }

    async fn mount_single_image(server: &MockServer, reference: &str, digest: &str) {
        Mock::given(method("GET"))
            .and(path(format!("/v2/app/manifests/{reference}")))
            .respond_with(manifest_response(
                digest,
                json!({
                    "mediaType": OCI_MANIFEST,
                    "config": {"digest": "sha256:cfg", "size": 10},
                    "layers": [{"digest": "sha256:l1", "size": 100}, {"digest": "sha256:l2", "size": 50}]
                }),
            ))
            .mount(server)
            .await;
        Mock::given(method("GET"))
            .and(path("/v2/app/blobs/sha256:cfg"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "created": "2026-11-02T10:00:00Z",
                "os": "linux",
                "architecture": "amd64",
                "config": {"Labels": {"maintainer": "me"}},
                "history": [
                    {"created_by": "/bin/sh -c #(nop) ADD file:abc in / "},
                    {"created_by": "/bin/sh -c #(nop)  ENV PATH=/bin", "empty_layer": true},
                    {"created_by": "RUN /bin/sh -c apk add   curl # buildkit"}
                ]
            })))
            .mount(server)
            .await;
    }

    #[tokio::test]
    async fn catalog_follows_link_header() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v2/_catalog"))
            .and(query_param("last", "b"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"repositories": ["c"]})))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/v2/_catalog"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("Link", "</v2/_catalog?last=b&n=100>; rel=\"next\"")
                    .set_body_json(json!({"repositories": ["a", "b"]})),
            )
            .mount(&server)
            .await;

        assert_eq!(
            registry(&server).repositories().await.unwrap(),
            ["a", "b", "c"]
        );
    }

    #[tokio::test]
    async fn tags_handle_null_and_sort() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v2/team/app/tags/list"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"name": "team/app", "tags": ["v2", "latest", "v1"]})),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/v2/empty/tags/list"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"name": "empty", "tags": null})),
            )
            .mount(&server)
            .await;

        let registry = registry(&server);
        assert_eq!(
            registry.tags("team/app").await.unwrap(),
            ["latest", "v1", "v2"]
        );
        assert!(registry.tags("empty").await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn bearer_challenge_fetches_and_reuses_token() {
        let server = MockServer::start().await;
        let realm = format!("{}/token", server.uri());
        Mock::given(method("GET"))
            .and(path("/token"))
            .and(query_param("service", "reg"))
            .and(query_param("scope", "registry:catalog:*"))
            .and(header("authorization", "Basic dXNlcjpwYXNz"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"token": "tok"})))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/v2/_catalog"))
            .and(header("authorization", "Bearer tok"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"repositories": ["a"]})))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/v2/_catalog"))
            .respond_with(ResponseTemplate::new(401).insert_header(
                "WWW-Authenticate",
                format!("Bearer realm=\"{realm}\",service=\"reg\",scope=\"registry:catalog:*\""),
            ))
            .mount(&server)
            .await;

        let registry =
            Registry::new(&server.uri(), Some(("user".into(), "pass".into())), false).unwrap();
        assert_eq!(registry.repositories().await.unwrap(), ["a"]);
        assert_eq!(registry.repositories().await.unwrap(), ["a"]);
    }

    #[tokio::test]
    async fn basic_auth_rejected_is_unauthorized() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v2/_catalog"))
            .respond_with(
                ResponseTemplate::new(401).insert_header("WWW-Authenticate", "Basic realm=\"reg\""),
            )
            .mount(&server)
            .await;

        let err = registry(&server).repositories().await.unwrap_err();
        assert!(matches!(err, Error::Unauthorized(_)), "{err:?}");
    }

    #[tokio::test]
    async fn single_arch_image_details() {
        let server = MockServer::start().await;
        mount_single_image(&server, "latest", "sha256:top").await;

        let image = registry(&server).image("app", "latest").await.unwrap();
        assert_eq!(image.digest, "sha256:top");
        assert_eq!(image.size, 150);
        assert_eq!(image.platform.as_deref(), Some("linux/amd64"));
        assert!(image.platforms.is_empty());
        assert_eq!(image.created.as_deref(), Some("2026-11-02T10:00:00Z"));
        assert_eq!(image.labels["maintainer"], "me");
        assert_eq!(
            image.layers,
            [
                Layer {
                    size: Some(100),
                    command: "ADD file:abc in /".into()
                },
                Layer {
                    size: None,
                    command: "ENV PATH=/bin".into()
                },
                Layer {
                    size: Some(50),
                    command: "RUN /bin/sh -c apk add curl".into()
                },
            ]
        );
    }

    #[tokio::test]
    async fn multi_arch_prefers_linux_amd64_and_skips_attestations() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v2/app/manifests/multi"))
            .respond_with(manifest_response(
                "sha256:index",
                json!({
                    "mediaType": OCI_INDEX,
                    "manifests": [
                        {"digest": "sha256:arm", "size": 1, "platform": {"os": "linux", "architecture": "arm64", "variant": "v8"}},
                        {"digest": "sha256:amd", "size": 1, "platform": {"os": "linux", "architecture": "amd64"}},
                        {"digest": "sha256:att", "size": 1, "platform": {"os": "unknown", "architecture": "unknown"}}
                    ]
                }),
            ))
            .mount(&server)
            .await;
        mount_single_image(&server, "sha256:amd", "sha256:amd").await;

        let image = registry(&server).image("app", "multi").await.unwrap();
        assert_eq!(image.digest, "sha256:index");
        assert_eq!(image.platforms, ["linux/arm64/v8", "linux/amd64"]);
        assert_eq!(image.platform.as_deref(), Some("linux/amd64"));
        assert_eq!(image.size, 150);
    }

    #[tokio::test]
    async fn delete_resolves_digest_then_deletes() {
        let server = MockServer::start().await;
        Mock::given(method("HEAD"))
            .and(path("/v2/app/manifests/v1"))
            .respond_with(
                ResponseTemplate::new(200).insert_header("Docker-Content-Digest", "sha256:abc"),
            )
            .mount(&server)
            .await;
        Mock::given(method("DELETE"))
            .and(path("/v2/app/manifests/sha256:abc"))
            .respond_with(ResponseTemplate::new(202))
            .expect(1)
            .mount(&server)
            .await;

        assert_eq!(
            registry(&server).delete_tag("app", "v1").await.unwrap(),
            "sha256:abc"
        );
    }

    #[tokio::test]
    async fn delete_disabled_is_reported() {
        let server = MockServer::start().await;
        Mock::given(method("HEAD"))
            .and(path("/v2/app/manifests/v1"))
            .respond_with(
                ResponseTemplate::new(200).insert_header("Docker-Content-Digest", "sha256:abc"),
            )
            .mount(&server)
            .await;
        Mock::given(method("DELETE"))
            .respond_with(ResponseTemplate::new(405))
            .mount(&server)
            .await;

        let err = registry(&server).delete_tag("app", "v1").await.unwrap_err();
        assert!(matches!(err, Error::DeleteDisabled), "{err:?}");
    }

    #[tokio::test]
    async fn missing_manifest_is_not_found() {
        let server = MockServer::start().await;
        let err = registry(&server).image("app", "nope").await.unwrap_err();
        assert!(matches!(err, Error::NotFound(_)), "{err:?}");
    }

    #[test]
    fn helpers() {
        assert_eq!(normalize_url("localhost:5000"), "http://localhost:5000");
        assert_eq!(
            normalize_url("registry.example.com"),
            "https://registry.example.com"
        );
        assert_eq!(normalize_url("http://x:5000"), "http://x:5000");
        assert_eq!(
            scope_for("v2/a/b/manifests/x", &Method::GET),
            "repository:a/b:pull"
        );
        assert_eq!(
            scope_for("v2/a/manifests/x", &Method::DELETE),
            "repository:a:pull,push,delete"
        );
        assert_eq!(scope_for("v2/_catalog", &Method::GET), "registry:catalog:*");

        let c = Challenge::parse_bearer(
            "Bearer realm=\"https://auth/token\",service=\"reg\",scope=\"repository:a:pull,push\"",
        )
        .unwrap();
        assert_eq!(c.realm, "https://auth/token");
        assert_eq!(c.service.as_deref(), Some("reg"));
        assert_eq!(c.scope.as_deref(), Some("repository:a:pull,push"));
        assert!(Challenge::parse_bearer("Basic realm=\"x\"").is_none());
    }
}
