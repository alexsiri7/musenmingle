//! The Requesty client's handling of its two endpoints' responses: errors
//! reported inside a 200, non-JSON and choiceless bodies, timeouts, the
//! bearer key never leaking into an error, and the embeddings index/position
//! mapping and malformed-response rejections. Never hits the real network.

use std::time::Duration;

use musenmingle::enrich::requesty::{CallError, Requesty};
use serde_json::json;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const TIMEOUT: Duration = Duration::from_secs(5);

#[tokio::test]
async fn chat_error_inside_a_200_is_an_error_not_a_completion() {
    let server = MockServer::start().await;
    let client = Requesty::new(&server.uri(), "sk-test-SECRET").unwrap();

    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "error": { "message": "Insufficient credits, please top up" }
        })))
        .mount(&server)
        .await;
    assert_eq!(
        client.chat(&json!({}), TIMEOUT).await.unwrap_err(),
        CallError::Http {
            status: 502,
            message: "Insufficient credits, please top up".into()
        }
    );

    server.reset().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "error": "boom" })))
        .mount(&server)
        .await;
    assert_eq!(
        client.chat(&json!({}), TIMEOUT).await.unwrap_err(),
        CallError::Http {
            status: 502,
            message: "boom".into()
        }
    );
}

#[tokio::test]
async fn chat_rejects_non_json_and_choiceless_bodies() {
    let server = MockServer::start().await;
    let client = Requesty::new(&server.uri(), "sk-test-SECRET").unwrap();

    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_string("<html>gateway</html>"))
        .mount(&server)
        .await;
    let err = client.chat(&json!({}), TIMEOUT).await.unwrap_err();
    match err {
        CallError::BadResponse(m) => assert!(m.starts_with("not JSON"), "{m}"),
        other => panic!("expected BadResponse, got {other:?}"),
    }

    server.reset().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "usage": {} })))
        .mount(&server)
        .await;
    assert_eq!(
        client.chat(&json!({}), TIMEOUT).await.unwrap_err(),
        CallError::BadResponse("no choices".into())
    );
}

#[tokio::test]
async fn chat_timeout_is_a_transport_error_without_url_or_key() {
    let server = MockServer::start().await;
    let client = Requesty::new(&server.uri(), "sk-test-SECRET").unwrap();

    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({}))
                .set_delay(Duration::from_secs(2)),
        )
        .mount(&server)
        .await;
    let err = client
        .chat(&json!({}), Duration::from_millis(100))
        .await
        .unwrap_err();
    assert!(matches!(err, CallError::Transport(_)), "{err:?}");
    let s = err.to_string();
    assert!(!s.contains("sk-test-SECRET"));
    assert!(!s.contains(&server.uri()));
}

#[tokio::test]
async fn sends_the_key_only_as_a_bearer_token_and_never_in_errors() {
    let server = MockServer::start().await;
    let client = Requesty::new(&server.uri(), "sk-test-SECRET").unwrap();

    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .and(header("authorization", "Bearer sk-test-SECRET"))
        .respond_with(ResponseTemplate::new(401).set_body_json(json!({
            "error": { "message": "invalid token" }
        })))
        .mount(&server)
        .await;
    let err = client.chat(&json!({}), TIMEOUT).await.unwrap_err();
    assert_eq!(
        err,
        CallError::Http {
            status: 401,
            message: "invalid token".into()
        }
    );
    assert!(!err.to_string().contains("sk-test-SECRET"), "{err}");
}

#[tokio::test]
async fn embed_maps_vectors_back_by_index_or_position() {
    let server = MockServer::start().await;
    let client = Requesty::new(&server.uri(), "sk-test-SECRET").unwrap();
    let inputs = ["a".to_string(), "b".to_string(), "c".to_string()];

    Mock::given(method("POST"))
        .and(path("/v1/embeddings"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [
                { "index": 2, "embedding": [2.0] },
                { "index": 0, "embedding": [0.0] },
                { "index": 1, "embedding": [1.0] },
            ],
            "usage": { "prompt_tokens": 7 }
        })))
        .mount(&server)
        .await;
    let (vectors, usage) = client.embed("m", &inputs, TIMEOUT).await.unwrap();
    assert_eq!(vectors, [vec![0.0f32], vec![1.0f32], vec![2.0f32]]);
    assert_eq!(usage.prompt_tokens, 7);

    server.reset().await;
    Mock::given(method("POST"))
        .and(path("/v1/embeddings"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [
                { "embedding": [0.0] },
                { "embedding": [1.0] },
                { "embedding": [2.0] },
            ],
            "usage": { "prompt_tokens": 7 }
        })))
        .mount(&server)
        .await;
    let (vectors, usage) = client.embed("m", &inputs, TIMEOUT).await.unwrap();
    assert_eq!(vectors, [vec![0.0f32], vec![1.0f32], vec![2.0f32]]);
    assert_eq!(usage.prompt_tokens, 7);
}

#[tokio::test]
async fn embed_rejects_malformed_responses() {
    let server = MockServer::start().await;
    let client = Requesty::new(&server.uri(), "sk-test-SECRET").unwrap();

    let cases: Vec<(serde_json::Value, Vec<String>, &str)> = vec![
        (json!({}), vec!["a".into()], "no data"),
        (
            json!({ "data": [{ "index": 0 }] }),
            vec!["a".into()],
            "embedding missing",
        ),
        (
            json!({ "data": [{ "index": 0, "embedding": ["x"] }] }),
            vec!["a".into()],
            "embedding is not numeric",
        ),
        (
            json!({ "data": [{ "index": 5, "embedding": [1.0] }] }),
            vec!["a".into()],
            "index 5 out of range",
        ),
        (
            json!({ "data": [] }),
            vec!["a".into()],
            "an input got no embedding",
        ),
        (
            json!({ "data": [
                { "index": 0, "embedding": [1.0] },
                { "index": 0, "embedding": [2.0] },
            ] }),
            vec!["a".into(), "b".into()],
            "an input got no embedding",
        ),
    ];

    for (body, inputs, expected) in cases {
        server.reset().await;
        Mock::given(method("POST"))
            .and(path("/v1/embeddings"))
            .respond_with(ResponseTemplate::new(200).set_body_json(body.clone()))
            .mount(&server)
            .await;
        assert_eq!(
            client.embed("m", &inputs, TIMEOUT).await,
            Err(CallError::BadResponse(expected.into())),
            "{body}"
        );
    }
}
