//! クラスタとの読み書き（Lease の読み取りと、注記の書き込み）。
//!
//! 設定のファイル（occupancy-gate.json の server・serverName・ca・token・lease）を使い、
//! 設定の Lease 1 つだけを読み書きする（鍵は、その Lease の get・update だけを持つものにする）。
//! クラスタの時刻は、応答の Date ヘッダーから取る（扉の判定は機械の時計を使わない）。

use std::collections::BTreeMap;

use kube::Client;
use kube::client::Body;
use kube::config::{Config, KubeConfigOptions, Kubeconfig};
use serde::Deserialize;
use serde_json::{Value, json};

/// 設定のファイルの中身。
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentConfig {
    pub server: String,
    pub server_name: String,
    /// クラスタの CA（PEM）。
    pub ca: String,
    pub token: String,
}

impl std::fmt::Debug for AgentConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // トークンは書き出さない
        f.debug_struct("AgentConfig")
            .field("server", &self.server)
            .field("server_name", &self.server_name)
            .finish_non_exhaustive()
    }
}

/// 読み書きする Lease（設定ファイルの lease）。
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LeaseRef {
    pub namespace: String,
    pub name: String,
}

impl LeaseRef {
    pub fn path(&self) -> String {
        format!(
            "/apis/coordination.k8s.io/v1/namespaces/{}/leases/{}",
            self.namespace, self.name
        )
    }
}

/// 設定から kubeconfig を組み立てる（ファイルには書かない）。
pub fn kubeconfig(cfg: &AgentConfig) -> Result<Kubeconfig, String> {
    let ca_b64 = base64_encode(cfg.ca.as_bytes());
    let doc = json!({
        "apiVersion": "v1",
        "kind": "Config",
        "clusters": [{ "name": "cluster", "cluster": {
            "server": cfg.server,
            "tls-server-name": cfg.server_name,
            "certificate-authority-data": ca_b64,
        }}],
        "users": [{ "name": "agent", "user": { "token": cfg.token } }],
        "contexts": [{ "name": "cluster", "context": { "cluster": "cluster", "user": "agent" } }],
        "current-context": "cluster",
    });
    Kubeconfig::from_yaml(&doc.to_string()).map_err(|e| e.to_string())
}

/// 読み書きの相手。
pub struct Cluster {
    client: Client,
    lease: LeaseRef,
}

/// 1 回の読み取りの中身。
#[derive(Clone, Debug, PartialEq)]
pub struct Fetched {
    /// 読んだ Lease（resourceVersion を含む）。書くときはこれに注記を入れて送る。
    pub lease: Value,
    pub annotations: BTreeMap<String, String>,
    pub date: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum WriteError {
    /// 読んだ後にほかの書き手が Lease を変えた（409）。読み直して判定し直す。
    Conflict,
    Other(String),
}

impl Cluster {
    pub async fn new(cfg: &AgentConfig, lease: LeaseRef) -> Result<Self, String> {
        let config =
            Config::from_custom_kubeconfig(kubeconfig(cfg)?, &KubeConfigOptions::default())
                .await
                .map_err(|e| e.to_string())?;
        let client = Client::try_from(config).map_err(|e| e.to_string())?;
        Ok(Cluster { client, lease })
    }

    /// Lease を読む。
    pub async fn read(&self) -> Result<Fetched, String> {
        let req = http::Request::get(self.lease.path())
            .header(http::header::ACCEPT, "application/json")
            .body(Body::from(Vec::new()))
            .map_err(|e| e.to_string())?;
        let res = self.client.send(req).await.map_err(|e| e.to_string())?;
        let status = res.status();
        let date = res
            .headers()
            .get(http::header::DATE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let bytes = res
            .into_body()
            .collect_bytes()
            .await
            .map_err(|e| e.to_string())?;
        if !status.is_success() {
            return Err(format!("Lease を読めなかった（{status}）"));
        }
        let v: Value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
        Ok(Fetched {
            annotations: annotations_of(&v),
            lease: v,
            date,
        })
    }

    /// 読んだ Lease に注記を入れたものを update で送る（鍵の権限 get・update の中）。
    pub async fn write(&self, lease: &Value) -> Result<(), WriteError> {
        let other = |e: String| WriteError::Other(e);
        let req = http::Request::put(self.lease.path())
            .header(http::header::CONTENT_TYPE, "application/json")
            .header(http::header::ACCEPT, "application/json")
            .body(Body::from(
                serde_json::to_vec(lease).map_err(|e| other(e.to_string()))?,
            ))
            .map_err(|e| other(e.to_string()))?;
        let res = self
            .client
            .send(req)
            .await
            .map_err(|e| other(e.to_string()))?;
        let status = res.status();
        if status.is_success() {
            return Ok(());
        }
        if status == http::StatusCode::CONFLICT {
            return Err(WriteError::Conflict);
        }
        // 422 なら、どの欄の何がだめかを Status の message から出す
        let bytes = res.into_body().collect_bytes().await.unwrap_or_default();
        let message = serde_json::from_slice::<Value>(&bytes)
            .ok()
            .and_then(|v| v["message"].as_str().map(str::to_string))
            .unwrap_or_default();
        Err(other(format!("注記を書けなかった（{status}）：{message}")))
    }
}

/// Lease の JSON から、文字列の注記だけを取り出す。
pub fn annotations_of(lease: &Value) -> BTreeMap<String, String> {
    lease["metadata"]["annotations"]
        .as_object()
        .map(|m| {
            m.iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                .collect()
        })
        .unwrap_or_default()
}

fn base64_encode(input: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_の書き方() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn 設定から_kubeconfig_を組み立てる() {
        let cfg = AgentConfig {
            server: "https://192.0.2.10:8443".into(),
            server_name: "k8s-api.example.invalid".into(),
            ca: "-----BEGIN CERTIFICATE-----\nMIIB\n-----END CERTIFICATE-----\n".into(),
            token: "t0ken".into(),
        };
        let kc = kubeconfig(&cfg).unwrap();
        let c = kc.clusters[0].cluster.as_ref().unwrap();
        assert_eq!(c.server.as_deref(), Some("https://192.0.2.10:8443"));
        assert_eq!(
            c.tls_server_name.as_deref(),
            Some("k8s-api.example.invalid")
        );
        assert!(
            !format!("{cfg:?}").contains("t0ken"),
            "設定を書き出してもトークンは出ない"
        );
    }

    #[test]
    fn lease_の_json_から注記を取り出す() {
        let v = json!({"metadata":{"annotations":{"a":"1","b":2}}});
        let a = annotations_of(&v);
        assert_eq!(a.get("a").map(String::as_str), Some("1"));
        assert!(!a.contains_key("b"));
        assert!(annotations_of(&json!({"metadata":{}})).is_empty());
        assert_eq!(
            LeaseRef {
                namespace: "ns".into(),
                name: "machine".into()
            }
            .path(),
            "/apis/coordination.k8s.io/v1/namespaces/ns/leases/machine"
        );
    }
}
