use super::*;

async fn check_credential_availability(channel: bool) {
    let mut fixture = native_fixture().await;
    fixture.store.set_detailed_logging(true).await.unwrap();
    let mut input = model_input();
    input.group_name = Some("isolated".into());
    input.model_id = "bound".into();
    input.base_url = format!("http://127.0.0.1:{}/v1", fixture.port);
    input.api_key = uuid::Uuid::new_v4().simple().to_string();
    if channel {
        fixture
            .control
            .save_channel_draft(
                ChannelInput {
                    id: None,
                    name: "isolated".into(),
                    protocol: ProviderType::OpenAiChat,
                    base_url: input.base_url.clone(),
                    use_full_url: false,
                    api_key: input.api_key.clone(),
                },
                std::slice::from_ref(&input.model_id),
                "",
                &std::collections::BTreeMap::new(),
            )
            .await
            .unwrap();
    } else {
        fixture.store.create_model(&input).await.unwrap();
    }
    let model = fixture
        .store
        .models()
        .await
        .unwrap()
        .into_iter()
        .find(|model| model.model_id == input.model_id)
        .unwrap();
    let reference = &model.credential_ref;
    assert!(uuid::Uuid::parse_str(reference).is_ok());
    let (ciphertext, created_at_ms): (Vec<u8>, i64) = sqlx::query_as(
        "SELECT ciphertext, created_at_ms FROM credentials WHERE credential_ref = ?1",
    )
    .bind(reference)
    .fetch_one(fixture.store.pool())
    .await
    .unwrap();
    assert!(!ciphertext
        .windows(input.api_key.len())
        .any(|window| window == input.api_key.as_bytes()));
    let unavailable = cursor_server::Error::CredentialsUnavailable.to_string();
    let check_public = |text: &str| {
        assert!(!text.contains(reference));
        assert!(!text.contains(&input.api_key));
    };

    for stage in ["initial", "offline", "restored"] {
        match stage {
            "offline" => {
                sqlx::query("DELETE FROM credentials WHERE credential_ref = ?1")
                    .bind(reference)
                    .execute(fixture.store.pool())
                    .await
                    .unwrap();
            }
            "restored" => {
                sqlx::query(
                    "INSERT INTO credentials(credential_ref, ciphertext, created_at_ms)
                     VALUES (?1, ?2, ?3)",
                )
                .bind(reference)
                .bind(&ciphertext)
                .bind(created_at_ms)
                .execute(fixture.store.pool())
                .await
                .unwrap();
            }
            _ => {}
        }
        let (status, catalog) = send(
            fixture.router.clone(),
            "GET",
            "/byok/v1/models",
            Some(TEST_API_KEY),
            json!({}),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(catalog.contains("isolated/bound"));
        check_public(&catalog);
        for (path, body) in [
            (
                "chat/completions",
                json!({"model":"isolated/bound","stream":true,
                    "messages":[{"role":"user","content":"hello"}]}),
            ),
            (
                "responses",
                json!({"model":"isolated/bound","input":"hello"}),
            ),
        ] {
            let (status, reply) = send(
                fixture.router.clone(),
                "POST",
                &format!("/byok/v1/{path}"),
                Some(TEST_API_KEY),
                body,
            )
            .await;
            check_public(&reply);
            if stage == "offline" {
                assert_eq!(status, StatusCode::BAD_GATEWAY);
                assert!(reply.contains(&unavailable));
            } else {
                assert_eq!(status, StatusCode::OK);
                assert!(reply.contains("hello"));
                let (headers, forwarded, uri) = fixture.requests.try_recv().unwrap();
                assert!(headers[header::AUTHORIZATION] == format!("Bearer {}", input.api_key));
                assert!(headers.values().all(|value| !value
                    .as_bytes()
                    .windows(reference.len())
                    .any(|bytes| bytes == reference.as_bytes())));
                check_public(&forwarded.to_string());
                check_public(&uri.to_string());
            }
            assert!(fixture.requests.is_empty());
        }
    }

    let calls = fixture.store.llm_calls(10).await.unwrap();
    assert_eq!(calls.len(), 6);
    assert_eq!(
        calls.iter().filter(|call| call.status == "error").count(),
        2
    );
    for call in calls {
        let attempts = fixture.control.call_attempts(&call.call_id).await.unwrap();
        let request = fixture.store.llm_call_request(&call.call_id).await.unwrap();
        check_public(&serde_json::to_string(&(&call, &attempts, &request)).unwrap());
        assert_eq!(attempts.len(), 1);
        let attempt = &attempts[0];
        assert_eq!(attempt.status, call.status);
        assert_eq!(attempt.send_state, call.send_state);
        assert_eq!(attempt.error_kind, call.error_kind);
        if call.status == "error" {
            assert_eq!(call.send_state, SendState::FailedBeforeSend);
            assert_eq!(call.error_kind.as_deref(), Some("configuration"));
            assert!(call.error_message.as_ref() == Some(&unavailable));
            assert!(
                call.request_started_at_ms.is_none() && attempt.request_started_at_ms.is_none()
            );
            assert!(call.http_status.is_none() && attempt.http_status.is_none());
            assert!(call.usage.is_none() && call.estimated_cost_usd.is_none());
            assert!(request.is_none());
        } else {
            assert_eq!(call.status, "completed");
            assert_eq!(call.send_state, SendState::ResponseReceived);
            assert!(request.is_some());
        }
    }
}

#[tokio::test]
async fn standalone_model_credentials_are_resolved_only_when_sending() {
    check_credential_availability(false).await;
}

#[tokio::test]
async fn channel_credentials_are_resolved_only_when_sending() {
    check_credential_availability(true).await;
}
