//! A cluster is created and its operation, which Kubernetes names in its
//! region, waited on through the generated client, against a fake
//! transport that keeps what it is sent.

use std::sync::{Arc, Mutex};

use fake_server::{FakeServer, Received, Response};
use origincloud_core::{AccessToken, Client};
use origincloud_kubernetes::v1beta1::{Cluster, ClusterClient, CreateClusterRequest, cluster};
use serde_json::{Value, json};

const REGION: &str = "projects/p/regions/eu-central1";
const CLUSTER: &str = "projects/p/regions/eu-central1/clusters/c1";
const OPERATION: &str = "projects/p/regions/eu-central1/operations/op-1";

/// What the fake service keeps: the calls it was sent.
#[derive(Default)]
struct Store {
    calls: Vec<Received>,
}

fn cluster(state: &str) -> Value {
    json!({
        "@type": "type.googleapis.com/origincloud.kubernetes.v1beta1.Cluster",
        "name": CLUSTER,
        "kubernetesVersion": "1.34",
        "state": state
    })
}

fn answer(store: &Mutex<Store>, r: Received) -> Response {
    let mut store = store.lock().unwrap();
    let response = match (r.method.as_str(), r.path.as_str()) {
        ("POST", p) if p == format!("/v1beta1/{REGION}/clusters") => {
            assert_eq!(r.query_values("requestId"), ["given"]);
            let body: Value = serde_json::from_slice(&r.body).unwrap();
            assert_eq!(body, json!({"kubernetesVersion": "1.34"}));
            json!({"name": OPERATION, "metadata": cluster("PROVISIONING")})
        }
        ("POST", p) if p == format!("/v1beta1/{OPERATION}:wait") => {
            json!({"name": OPERATION, "done": true, "response": cluster("RUNNING")})
        }
        _ => {
            return Response::json(r#"{"code":"NOT_FOUND","message":"no such route"}"#)
                .with_status(404);
        }
    };
    store.calls.push(r);
    Response::json(response.to_string())
}

#[tokio::test]
async fn a_cluster_is_created_and_its_regional_operation_waited_on() {
    let store = Arc::new(Mutex::new(Store::default()));
    let kept = Arc::clone(&store);
    let server = FakeServer::start(move |r| {
        let response = answer(&kept, r);
        async move { response }
    })
    .await;
    let client = Client::builder()
        .endpoint(server.url())
        .credentials(AccessToken::new("t"))
        .build()
        .unwrap();
    let clusters = ClusterClient::new(&client);

    let mut operation = clusters
        .create_cluster(CreateClusterRequest {
            parent: REGION.to_owned(),
            cluster: Some(Cluster {
                kubernetes_version: "1.34".to_owned(),
                ..Default::default()
            }),
            request_id: "given".to_owned(),
        })
        .await
        .unwrap();
    assert_eq!(operation.name(), OPERATION);
    assert!(!operation.done());

    let created = operation.wait().await.unwrap();
    assert_eq!(created.name, CLUSTER);
    assert_eq!(created.state(), cluster::State::Running);

    let store = store.lock().unwrap();
    let paths: Vec<&str> = store.calls.iter().map(|c| c.path.as_str()).collect();
    assert_eq!(
        paths,
        [
            format!("/v1beta1/{REGION}/clusters"),
            format!("/v1beta1/{OPERATION}:wait"),
        ]
    );
}
