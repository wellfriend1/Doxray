//! The etcd v3 JSON gateway supplies linearizable reads, leases and CAS.

use std::io::{self, Read};
use std::path::Path;
use std::time::Duration;

use base64::{Engine, engine::general_purpose::STANDARD};
use reqwest::blocking::Client;
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use url::Url;

use crate::RunError;
use crate::store::Result;

pub(super) struct Store {
    client: Client,
    endpoints: Vec<Url>,
    cluster: String,
}

impl Store {
    pub(super) fn open(
        endpoints: &[String],
        cluster: u64,
        ca: &Path,
        identity: &Path,
    ) -> Result<Self> {
        let mut peers = Vec::new();
        for value in endpoints {
            let url = Url::parse(value).map_err(|_| invalid("invalid etcd endpoint URL"))?;
            if url.scheme() != "https"
                || url.host().is_none()
                || !url.username().is_empty()
                || url.password().is_some()
                || url.path() != "/"
                || url.query().is_some()
                || url.fragment().is_some()
                || peers.contains(&url)
            {
                return Err(invalid("etcd endpoints must be distinct HTTPS origins"));
            }
            peers.push(url);
        }
        if !(3..=7).contains(&peers.len()) || peers.len() % 2 == 0 || cluster == 0 {
            return Err(invalid(
                "quorum requires three, five or seven endpoint origins and a cluster ID",
            ));
        }
        let cert = reqwest::Certificate::from_pem(&secret(ca)?).map_err(io::Error::other)?;
        let identity = reqwest::Identity::from_pem(&secret(identity)?).map_err(io::Error::other)?;
        let client = Client::builder()
            .https_only(true)
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .tls_built_in_root_certs(false)
            .add_root_certificate(cert)
            .identity(identity)
            .connect_timeout(Duration::from_secs(2))
            .timeout(Duration::from_secs(5))
            .build()
            .map_err(io::Error::other)?;
        Ok(Self {
            client,
            endpoints: peers,
            cluster: cluster.to_string(),
        })
    }

    fn call(&self, method: &str, input: &Value) -> Result<Value> {
        let mut payload = serde_json::to_vec(input)?;
        for endpoint in &self.endpoints {
            let url = endpoint.join(method).expect("fixed etcd API path");
            let reply = self
                .client
                .post(url)
                .header("Content-Type", "application/json")
                .body(std::mem::take(&mut payload))
                .send();
            if let Ok(reply) = reply
                && reply.status().is_success()
            {
                let mut bytes = Vec::new();
                if reply.take((2 << 20) + 1).read_to_end(&mut bytes).is_ok()
                    && bytes.len() <= 2 << 20
                    && let Ok(value) = serde_json::from_slice::<Value>(&bytes)
                    && value["header"]["cluster_id"].as_str() == Some(self.cluster.as_str())
                {
                    return Ok(value);
                }
            }
            payload = serde_json::to_vec(input)?;
        }
        Err(RunError::Conflict(
            "etcd quorum response unavailable or cluster identity differs".into(),
        ))
    }

    pub(super) fn get<T: DeserializeOwned>(&self, key: &str) -> Result<Option<T>> {
        let reply = self.call(
            "v3/kv/range",
            &json!({"key": STANDARD.encode(key), "serializable": false}),
        )?;
        Self::decode_range(&reply, key)
    }

    pub(super) fn get_many<T: DeserializeOwned>(&self, keys: &[String]) -> Result<Vec<Option<T>>> {
        self.get_many_at(keys, None)
    }

    pub(super) fn read_revision(&self, key: &str) -> Result<i64> {
        let reply = self.call(
            "v3/kv/range",
            &json!({"key": STANDARD.encode(key), "count_only": true, "serializable": false}),
        )?;
        reply["header"]["revision"]
            .as_str()
            .and_then(|revision| revision.parse::<i64>().ok())
            .filter(|&revision| revision > 0)
            .ok_or_else(|| invalid("invalid quorum snapshot revision"))
    }

    pub(super) fn get_many_at<T: DeserializeOwned>(
        &self,
        keys: &[String],
        revision: Option<i64>,
    ) -> Result<Vec<Option<T>>> {
        if keys.is_empty() || keys.len() > 16 {
            return Err(invalid("invalid quorum read window"));
        }
        let revision = revision.map(|value| value.to_string());
        let requests: Vec<_> = keys.iter().map(|key| {
            let mut range = json!({"key":STANDARD.encode(key),"serializable":false});
            if let Some(revision) = &revision {
                range["revision"] = json!(revision);
            }
            json!({"request_range": range})
        }).collect();
        let reply = self.call("v3/kv/txn", &json!({"success": requests}))?;
        let responses = reply["responses"]
            .as_array()
            .filter(|responses| responses.len() == keys.len())
            .ok_or_else(|| invalid("unexpected quorum read window response"))?;
        keys.iter()
            .zip(responses)
            .map(|(key, response)| {
                let range = response
                    .get("response_range")
                    .ok_or_else(|| invalid("missing quorum range response"))?;
                Self::decode_range(range, key)
            })
            .collect()
    }

    fn decode_range<T: DeserializeOwned>(reply: &Value, key: &str) -> Result<Option<T>> {
        if reply.get("kvs").is_none() {
            return Ok(None);
        }
        match reply["kvs"].as_array().map(Vec::as_slice) {
            Some([]) => Ok(None),
            Some([entry]) if entry["key"].as_str() == Some(STANDARD.encode(key).as_str()) => {
                let encoded = entry["value"]
                    .as_str()
                    .ok_or_else(|| invalid("missing etcd record value"))?;
                let data = STANDARD.decode(encoded).map_err(io::Error::other)?;
                Ok(Some(serde_json::from_slice(&data)?))
            }
            _ => Err(invalid("unexpected etcd range result")),
        }
    }

    /// Advance over a namespace without fetching metadata values or keeping a
    /// cluster-wide key list. Keys created behind the cursor enter the next pass.
    pub(super) fn keys_after(
        &self,
        prefix: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<(Vec<String>, bool)> {
        if !prefix.ends_with('/')
            || !(1..=128).contains(&limit)
            || after.is_some_and(|key| {
                !key.starts_with(prefix) || key.len() > 512 || key.as_bytes().contains(&0)
            })
        {
            return Err(invalid("invalid quorum key scan window"));
        }
        let mut end = prefix.as_bytes().to_vec();
        *end.last_mut().expect("nonempty prefix") += 1;
        let mut start = after.unwrap_or(prefix).as_bytes().to_vec();
        if after.is_some() {
            start.push(0);
        }
        let reply = self.call("v3/kv/range", &json!({
            "key": STANDARD.encode(start), "range_end": STANDARD.encode(end),
            "limit": limit.to_string(), "keys_only": true, "sort_order": "ASCEND", "sort_target": "KEY",
        }))?;
        let rows = match reply.get("kvs") {
            None => &[][..],
            Some(rows) => rows
                .as_array()
                .filter(|rows| rows.len() <= limit)
                .map(Vec::as_slice)
                .ok_or_else(|| invalid("quorum key scan exceeds its limit"))?,
        };
        let mut keys = Vec::with_capacity(rows.len());
        for entry in rows {
            let key = entry["key"]
                .as_str()
                .ok_or_else(|| invalid("missing quorum scan key"))?;
            let key = STANDARD.decode(key).map_err(io::Error::other)?;
            let key = String::from_utf8(key).map_err(io::Error::other)?;
            if !key.starts_with(prefix)
                || key.len() > 512
                || key.as_bytes().contains(&0)
                || keys
                    .last()
                    .map(String::as_str)
                    .or(after)
                    .is_some_and(|prior| prior >= key.as_str())
            {
                return Err(invalid(
                    "quorum key scan contains an out-of-order or out-of-scope key",
                ));
            }
            keys.push(key);
        }
        let more = reply["more"].as_bool().unwrap_or(false);
        if more && keys.is_empty() {
            return Err(invalid(
                "quorum key scan reported more keys without making progress",
            ));
        }
        Ok((keys, more))
    }

    pub(super) fn absent(key: &str) -> Value {
        json!({"key": STANDARD.encode(key), "result":"EQUAL", "target":"VERSION", "version":"0"})
    }

    pub(super) fn equal(key: &str, value: &impl Serialize) -> Result<Value> {
        Ok(
            json!({"key": STANDARD.encode(key), "result":"EQUAL", "target":"VALUE",
            "value": STANDARD.encode(serde_json::to_vec(value)?)}),
        )
    }

    pub(super) fn put(key: &str, value: &impl Serialize, lease: Option<&str>) -> Result<Value> {
        Ok(json!({"request_put":{
            "key":STANDARD.encode(key), "value":STANDARD.encode(serde_json::to_vec(value)?),
            "lease":lease.unwrap_or("0")
        }}))
    }

    pub(super) fn delete(key: &str) -> Value {
        json!({"request_delete_range":{"key":STANDARD.encode(key)}})
    }

    pub(super) fn delete_prefix(prefix: &str) -> Value {
        let mut end = prefix.as_bytes().to_vec();
        // Coordinator metadata prefixes always end in ASCII '/'.
        let last = end.last_mut().expect("nonempty key prefix");
        *last += 1;
        json!({"request_delete_range":{
            "key": STANDARD.encode(prefix), "range_end": STANDARD.encode(end)
        }})
    }

    pub(super) fn txn(&self, compare: &[Value], success: &[Value]) -> Result<bool> {
        let reply = self.call(
            "v3/kv/txn",
            &json!({"compare":compare, "success":success, "failure":[]}),
        )?;
        match reply.get("succeeded") {
            None => Ok(false), // protobuf JSON omits a false scalar
            Some(value) => value
                .as_bool()
                .ok_or_else(|| invalid("invalid etcd transaction result")),
        }
    }

    pub(super) fn grant(&self, ttl: u64) -> Result<String> {
        let reply = self.call("v3/lease/grant", &json!({"TTL":ttl.to_string()}))?;
        let id = reply["ID"]
            .as_str()
            .filter(|id| id.parse::<i64>().is_ok_and(|id| id > 0));
        id.map(str::to_owned)
            .ok_or_else(|| invalid("etcd returned an invalid lease"))
    }
}

fn secret(path: &Path) -> Result<Vec<u8>> {
    if !path.is_absolute() {
        return Err(invalid(
            "etcd certificate and identity must use absolute paths",
        ));
    }
    let mut data = Vec::new();
    std::fs::File::open(path)?
        .take((256 << 10) + 1)
        .read_to_end(&mut data)?;
    if data.len() > 256 << 10 {
        return Err(invalid("etcd certificate or identity exceeds its profile"));
    }
    Ok(data)
}

fn invalid(message: &str) -> RunError {
    RunError::Invalid(message.into())
}
