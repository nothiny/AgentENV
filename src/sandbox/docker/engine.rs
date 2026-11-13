use std::path::Path;

use anyhow::{ensure, Context, Result};
use reqwest::{Client, Method, Response, StatusCode};
use serde_json::Value;

#[derive(Clone)]
pub(super) struct Engine(Client);

impl Engine {
    pub(super) fn new(socket: &Path) -> Result<Self> {
        ensure!(
            socket.is_absolute(),
            "Docker Engine socket path must be absolute"
        );
        Ok(Self(
            Client::builder()
                .unix_socket(socket.to_path_buf())
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(std::time::Duration::from_secs(20))
                .build()?,
        ))
    }

    pub(super) async fn request(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, &str)],
        body: Option<&Value>,
    ) -> Result<Response> {
        let request = self
            .0
            .request(method, format!("http://docker/v1.44{path}"))
            .query(query);
        if let Some(body) = body {
            request.json(body)
        } else {
            request
        }
        .send()
        .await
        .context("contact Docker Engine")
    }

    pub(super) async fn inspect(&self, kind: &str, name: &str) -> Result<Option<Value>> {
        // Encode image references (including slashes) as one path parameter.
        let mut url = reqwest::Url::parse("http://docker/v1.44")?;
        url.path_segments_mut()
            .expect("hierarchical URL")
            .extend([kind, name]);
        if kind != "networks" {
            url.path_segments_mut()
                .expect("hierarchical URL")
                .push("json");
        }
        let response = self
            .0
            .get(url)
            .send()
            .await
            .context("inspect Docker resource")?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        Ok(Some(response.error_for_status()?.json().await?))
    }

    pub(super) async fn action(&self, id: &str, action: &str) -> Result<()> {
        let response = self
            .request(
                Method::POST,
                &format!("/containers/{id}/{action}"),
                &[],
                None,
            )
            .await?;
        ensure!(
            response.status().is_success() || response.status() == StatusCode::NOT_MODIFIED,
            "Docker {action} returned {}",
            response.status()
        );
        Ok(())
    }

    pub(super) async fn info(&self) -> Result<Value> {
        Ok(self
            .request(Method::GET, "/info", &[], None)
            .await?
            .error_for_status()?
            .json()
            .await?)
    }
}
