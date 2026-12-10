use super::CONVERGE;
use anyhow::{Context, Result, ensure};
use meshuptime_distributed_tests::{Mesh, http, sees};
use reqwest::Client;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

struct Node {
    http: Client,
    base: String,
    token: String,
}

impl Node {
    fn new(mesh: &Mesh, node: char) -> Result<Self> {
        Ok(Self {
            http: http(),
            base: mesh.base(node)?,
            token: mesh.token(),
        })
    }
    async fn get(&self, path: &str) -> Result<Value> {
        Ok(self
            .http
            .get(format!("{}/api/v1/{path}", self.base))
            .bearer_auth(&self.token)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    }
    async fn write(&self, name: &str, parent: Option<&Value>, key: Option<&str>) -> Result<Value> {
        Ok(self
            .request(name, parent, key)
            .await?
            .error_for_status()?
            .json()
            .await?)
    }
    async fn request(
        &self,
        name: &str,
        parent: Option<&Value>,
        key: Option<&str>,
    ) -> Result<reqwest::Response> {
        let collection = format!("{}/api/v1/monitors", self.base);
        let mut req = if let Some(old) = parent {
            self.http
                .put(format!("{collection}/{}", old["id"].as_str().unwrap()))
                .header(
                    "If-Match",
                    format!("\"{}\"", old["revision"]["id"].as_str().unwrap()),
                )
        } else {
            self.http.post(collection)
        };
        if let Some(key) = key {
            req = req.header("Idempotency-Key", key);
        }
        Ok(req.bearer_auth(&self.token).json(&json!({"name":name,"enabled":false,
            "interval_seconds":60,"timeout_ms":5000,"check":{"type":"tcp","host":"example.com","port":443}}))
            .send().await?)
    }
    async fn liveness(&self, id: &str) -> Result<String> {
        Ok(self.get("mesh").await?["peers"]
            .as_array()
            .context("peer list")?
            .iter()
            .find(|p| p["id"] == id)
            .and_then(|p| p["liveness"].as_str())
            .unwrap_or("unknown")
            .to_owned())
    }
    async fn monitors(&self) -> Result<Vec<Value>> {
        let page = self.get("monitors?limit=20").await?;
        ensure!(
            page["next_cursor"].is_null(),
            "unexpected extra monitors in the fresh mesh"
        );
        let mut items = page["items"].as_array().context("monitor list")?.clone();
        items.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
        Ok(items)
    }
}

#[tokio::test]
async fn d5_d7_partition_heals_with_identical_heads_conflicts_and_keyed_replays() -> Result<()> {
    let mesh = Mesh::up(3).await?;
    let (a, b, c) = (
        Node::new(&mesh, 'a')?,
        Node::new(&mesh, 'b')?,
        Node::new(&mesh, 'c')?,
    );
    let initial = a.write("original", None, None).await?;
    let id = initial["id"].as_str().unwrap();
    sees(&c.base, &c.token, id, CONVERGE).await?;
    let c_system = c.get("system").await?;
    let c_id = c_system["node_id"].as_str().context("node id")?;
    tokio::time::timeout(CONVERGE, async {
        while a.liveness(c_id).await? != "alive" {
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        anyhow::Ok(())
    })
    .await
    .context("C never became alive before the partition")??;
    mesh.partition('c', true, false)?;
    let isolated = tokio::time::timeout(Duration::from_secs(52), async {
        let x1 = a.write("left edit", Some(&initial), None).await?;
        let x2 = c.write("right edit", Some(&initial), None).await?;
        let y = c.write("new on C", None, None).await?;
        let k1 = a.write("keyed", None, Some("test-k")).await?;
        let k2 = c.write("keyed", None, Some("test-k")).await?;
        let z1 = a.write("before edit", None, Some("test-z")).await?;
        let edit = a.write("edited before replay", Some(&z1), None).await?;
        let replay = c.write("before edit", None, Some("test-z")).await?;
        for (left, right) in [(&k1, &k2), (&z1, &replay)] {
            ensure!(
                left["id"] == right["id"] && left["revision"]["id"] != right["revision"]["id"],
                "expected independent roots for one keyed monitor"
            );
        }
        // C remains ready throughout the observable liveness transition, while the
        // conflicting writes stay on their own sides of the partition.
        loop {
            c.http
                .get(format!("{}/readyz", c.base))
                .send()
                .await?
                .error_for_status()?;
            if matches!(a.liveness(c_id).await?.as_str(), "suspect" | "down") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        for (n, expected) in [(&a, &x1), (&c, &x2)] {
            ensure!(n.get(&format!("monitors/{id}")).await?["revision"] == expected["revision"]);
        }
        anyhow::Ok((x1, x2, edit, z1, k1, k2, y))
    })
    .await;
    mesh.heal('c')?;
    let (left, right, edit, original_z, k1, k2, y) =
        isolated.context("partition operation exceeded the short-isolation budget")??;
    let order = |v: &Value| {
        (
            v["revision"]["clock"].as_i64().unwrap(),
            v["revision"]["id"].as_str().unwrap().to_owned(),
        )
    };
    let (winner, loser) = if order(&left) > order(&right) {
        (left, right)
    } else {
        (right, left)
    };
    let healed = Instant::now();
    tokio::time::timeout(CONVERGE, async {
        loop {
            let (la, lb, lc) = tokio::try_join!(a.monitors(), b.monitors(), c.monitors())?;
            let x_ok = la.iter().any(|x| {
                x["id"] == id
                    && x["revision"] == winner["revision"]
                    && x["conflicts"]
                        .as_array()
                        .is_some_and(|rs| rs.contains(&loser["revision"]))
            });
            let edit_visible = la.iter().any(|z| {
                z["id"] == edit["id"]
                    && z["revision"] != original_z["revision"]
                    && (z["revision"] == edit["revision"]
                        || z["conflicts"]
                            .as_array()
                            .is_some_and(|rs| rs.contains(&edit["revision"])))
            });
            if la.len() == 4
                && la == lb
                && la == lc
                && x_ok
                && edit_visible
                && la.iter().any(|row| row["id"] == y["id"])
                && la.iter().any(|row| row["id"] == k1["id"])
                && a.liveness(c_id).await? == "alive"
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        anyhow::Ok(())
    })
    .await
    .context("replicas did not converge on the documented heads and preserved edits")??;
    // A retry on the third member now recognizes the already replicated operation.
    let retry = b.request("keyed", None, Some("test-k")).await?;
    ensure!(
        retry.status() == 200
            && retry
                .headers()
                .get("idempotent-replayed")
                .is_some_and(|v| v == "true")
    );
    ensure!(retry.json::<Value>().await?["id"] == k1["id"]);
    let history = format!(
        "monitors/{}/revisions",
        k1["id"].as_str().context("keyed id")?
    );
    for n in [&a, &b, &c] {
        tokio::time::timeout(CONVERGE, async {
            loop {
                let page = n.get(&history).await?;
                let roots = page["items"].as_array().context("keyed revision list")?;
                if roots.len() >= 2 {
                    ensure!(roots.len() == 2 && roots[0]["spec"] == roots[1]["spec"]);
                    for root in [&k1, &k2] {
                        ensure!(roots.iter().any(|r| r["id"] == root["revision"]["id"]));
                    }
                    return anyhow::Ok(());
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        })
        .await
        .context("keyed roots never propagated")??;
    }
    println!(
        "all three normalized monitor lists and peer liveness converged {:.2?} after heal",
        healed.elapsed()
    );
    Ok(())
}
