//! `UpstreamClient` against a local wiremock server. Real time, short durations.

use std::time::Duration;

use serde_json::{Value, json};
use undercroft_core::{SourceId, UnavailableReason};
use undercroft_upstream::{
    BreakerPolicy, BreakerState, Instant, RateLimit, RetryPolicy, SourcePolicy, StatusCode,
    USER_AGENT, UpstreamClient, UpstreamConfig, UpstreamError,
};
use wiremock::matchers::{header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn policy() -> SourcePolicy {
    SourcePolicy {
        connect_timeout: Duration::from_millis(500),
        timeout: Duration::from_millis(500),
        retry: RetryPolicy::NONE,
        ..SourcePolicy::default()
    }
}

/// Retries with a tiny backoff, so tests count attempts without waiting.
fn retrying(max_retries: u32) -> SourcePolicy {
    SourcePolicy {
        retry: RetryPolicy {
            max_retries,
            base_backoff: Duration::from_millis(10),
            max_backoff: Duration::from_millis(20),
        },
        ..policy()
    }
}

fn client(policy: SourcePolicy) -> UpstreamClient {
    UpstreamClient::new(SourceId::PostcodesIo, policy, &UpstreamConfig::default()).unwrap()
}

fn in_secs(secs: u64) -> Instant {
    Instant::now() + Duration::from_secs(secs)
}

#[tokio::test]
async fn sends_the_user_agent_and_returns_the_body() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/postcodes/BA11LN"))
        .and(query_param("filter", "country"))
        .and(header("user-agent", USER_AGENT))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"status": 200})))
        .expect(1)
        .mount(&server)
        .await;

    let response = client(policy())
        .get(format!("{}/postcodes/BA11LN", server.uri()))
        .query(&[("filter", "country")])
        .send(in_secs(5))
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.json::<Value>().unwrap(), json!({"status": 200}));
}

#[tokio::test]
async fn a_client_error_is_returned_for_the_source_to_judge() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(404).set_body_string("not found"))
        .mount(&server)
        .await;

    let response = client(policy())
        .get(server.uri())
        .send(in_secs(5))
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert_eq!(response.text().unwrap(), "not found");
    let error = response.error_for_status().unwrap_err();
    assert!(matches!(error, UpstreamError::Status { status } if status == 404));
}

#[tokio::test]
async fn a_slow_upstream_times_out_at_the_policy_timeout() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(5)))
        .mount(&server)
        .await;

    let started = Instant::now();
    let error = client(policy())
        .get(server.uri())
        .send(in_secs(10))
        .await
        .unwrap_err();

    assert!(matches!(error, UpstreamError::Timeout), "{error:?}");
    assert_eq!(error.unavailable_reason(), UnavailableReason::Timeout);
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[tokio::test]
async fn the_callers_deadline_cuts_an_attempt_short() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(5)))
        .mount(&server)
        .await;
    let generous = SourcePolicy {
        timeout: Duration::from_secs(30),
        ..policy()
    };

    let started = Instant::now();
    let error = client(generous)
        .get(server.uri())
        .send(Instant::now() + Duration::from_millis(200))
        .await
        .unwrap_err();

    assert!(matches!(error, UpstreamError::Timeout), "{error:?}");
    assert!(started.elapsed() < Duration::from_secs(1));
}

#[tokio::test]
async fn a_server_error_maps_to_upstream_error() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(502))
        .mount(&server)
        .await;

    let error = client(policy())
        .get(server.uri())
        .send(in_secs(5))
        .await
        .unwrap_err();

    assert!(matches!(error, UpstreamError::Status { status } if status == 502));
    assert_eq!(error.unavailable_reason(), UnavailableReason::UpstreamError);
}

#[tokio::test]
async fn a_refused_connection_is_a_transport_error() {
    // Bind and drop a listener so the port is (almost certainly) closed.
    // wiremock pools its servers, so dropping a `MockServer` would not do.
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let uri = format!("http://127.0.0.1:{port}/");

    let error = client(policy())
        .get(uri)
        .send(in_secs(5))
        .await
        .unwrap_err();

    assert!(matches!(error, UpstreamError::Transport(_)), "{error:?}");
    assert_eq!(error.unavailable_reason(), UnavailableReason::UpstreamError);
}

#[tokio::test]
async fn an_undecodable_body_is_a_decode_error() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_string("<html>"))
        .mount(&server)
        .await;

    let response = client(policy())
        .get(server.uri())
        .send(in_secs(5))
        .await
        .unwrap();

    let error = response.json::<Value>().unwrap_err();
    assert!(matches!(error, UpstreamError::Decode(_)), "{error:?}");
}

#[tokio::test]
async fn transient_failures_are_retried_until_one_succeeds() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(2)
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;

    let response = client(retrying(2))
        .get(server.uri())
        .send(in_secs(5))
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn retries_stop_when_the_budget_is_spent() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(503))
        .expect(3)
        .mount(&server)
        .await;

    let error = client(retrying(2))
        .get(server.uri())
        .send(in_secs(5))
        .await
        .unwrap_err();

    assert!(matches!(error, UpstreamError::Status { status } if status == 503));
}

#[tokio::test]
async fn a_slow_attempt_is_retried() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(5)))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let policy = SourcePolicy {
        timeout: Duration::from_millis(200),
        ..retrying(1)
    };

    let response = client(policy)
        .get(server.uri())
        .send(in_secs(5))
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn retries_never_run_past_the_deadline() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&server)
        .await;
    let policy = SourcePolicy {
        retry: RetryPolicy {
            max_retries: 1_000,
            base_backoff: Duration::from_millis(50),
            max_backoff: Duration::from_millis(100),
        },
        breaker: BreakerPolicy {
            failure_threshold: u32::MAX,
            ..BreakerPolicy::default()
        },
        ..policy()
    };

    let started = Instant::now();
    let deadline = started + Duration::from_millis(400);
    let error = client(policy)
        .get(server.uri())
        .send(deadline)
        .await
        .unwrap_err();

    // The last real failure, not a generic timeout, even when the deadline
    // cut the last retry short.
    assert!(
        matches!(error, UpstreamError::Status { status } if status == 503),
        "{error:?}"
    );
    // Nothing runs past the deadline; the margin is only for a loaded
    // machine waking the timer late.
    assert!(Instant::now() <= deadline + Duration::from_millis(200));
    let attempts = server.received_requests().await.unwrap().len();
    assert!((2..=10).contains(&attempts), "{attempts} attempts");
}

#[tokio::test]
async fn a_retry_cut_short_by_the_deadline_reports_the_failure_before_it() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(503).set_delay(Duration::from_millis(300)))
        .mount(&server)
        .await;

    // The retry starts at about 310 ms and is cut off at 500 ms.
    let deadline = Instant::now() + Duration::from_millis(500);
    let error = client(retrying(1))
        .get(server.uri())
        .send(deadline)
        .await
        .unwrap_err();

    assert!(
        matches!(error, UpstreamError::Status { status } if status == 503),
        "{error:?}"
    );
    assert_eq!(server.received_requests().await.unwrap().len(), 2);
}

#[tokio::test]
async fn posts_are_never_retried() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(503))
        .expect(1)
        .mount(&server)
        .await;

    let error = client(retrying(3))
        .post(server.uri())
        .body("query=SELECT")
        .send(in_secs(5))
        .await
        .unwrap_err();

    assert!(matches!(error, UpstreamError::Status { status } if status == 503));
}

#[tokio::test]
async fn a_permanent_server_error_is_not_retried() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(501))
        .expect(1)
        .mount(&server)
        .await;

    let error = client(retrying(3))
        .get(server.uri())
        .send(in_secs(5))
        .await
        .unwrap_err();

    assert!(matches!(error, UpstreamError::Status { status } if status == 501));
}

#[tokio::test]
async fn a_429_is_retried_after_its_retry_after() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "1"))
        .up_to_n_times(1)
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;

    let started = Instant::now();
    let response = client(retrying(1))
        .get(server.uri())
        .send(in_secs(5))
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    assert!(started.elapsed() >= Duration::from_secs(1));
}

#[tokio::test]
async fn a_429_that_asks_for_longer_than_the_deadline_fails_at_once() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "60"))
        .expect(1)
        .mount(&server)
        .await;

    let started = Instant::now();
    let error = client(retrying(3))
        .get(server.uri())
        .send(in_secs(5))
        .await
        .unwrap_err();

    assert!(
        matches!(error, UpstreamError::RateLimited { retry_after: Some(d) } if d.as_secs() == 60),
        "{error:?}"
    );
    assert_eq!(error.unavailable_reason(), UnavailableReason::RateLimited);
    assert!(started.elapsed() < Duration::from_secs(1));
}

#[tokio::test]
async fn the_rate_limit_refuses_what_it_cannot_grant_before_the_deadline() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;
    let client = client(SourcePolicy {
        rate_limit: Some(RateLimit::per_second(1)),
        ..policy()
    });

    let deadline = Instant::now() + Duration::from_millis(500);
    client.get(server.uri()).send(deadline).await.unwrap();
    let error = client.get(server.uri()).send(deadline).await.unwrap_err();

    assert!(
        matches!(error, UpstreamError::RateLimited { .. }),
        "{error:?}"
    );
    assert_eq!(error.unavailable_reason(), UnavailableReason::RateLimited);
}

#[tokio::test]
async fn the_concurrency_limit_queues_requests_within_the_deadline() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_millis(300)))
        .mount(&server)
        .await;
    let client = client(SourcePolicy {
        max_concurrency: 1,
        ..policy()
    });

    let started = Instant::now();
    let (first, second) = tokio::join!(
        client.get(server.uri()).send(in_secs(5)),
        client
            .get(server.uri())
            .send(started + Duration::from_millis(450)),
    );

    first.unwrap();
    // The second waited for the first's slot, then ran out of deadline.
    assert!(matches!(second, Err(UpstreamError::Timeout)), "{second:?}");
    assert_eq!(server.received_requests().await.unwrap().len(), 2);
}

#[tokio::test]
async fn a_request_that_never_gets_a_slot_spends_no_token() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_millis(600)))
        .mount(&server)
        .await;
    // One slot, and a token every 500 ms with no burst.
    let client = client(SourcePolicy {
        max_concurrency: 1,
        rate_limit: Some(RateLimit::per_second(2).with_burst(1)),
        timeout: Duration::from_secs(2),
        ..policy()
    });

    let started = Instant::now();
    let (first, second) = tokio::join!(
        client.get(server.uri()).send(in_secs(5)),
        // Queues behind the first for its slot and gives up at 550 ms, after
        // the next token (500 ms) but before the slot frees (600 ms).
        client
            .get(server.uri())
            .send(started + Duration::from_millis(550)),
    );
    first.unwrap();
    assert!(matches!(second, Err(UpstreamError::Timeout)), "{second:?}");

    // The token from 500 ms is still there: had the second taken it while
    // queueing, this one would wait for the next, at 1 s.
    let third = Instant::now();
    client.get(server.uri()).send(in_secs(5)).await.unwrap();
    let waited = third.elapsed().saturating_sub(Duration::from_millis(600));
    assert!(waited < Duration::from_millis(250), "waited {waited:?}");
}

#[tokio::test]
async fn the_breaker_opens_fails_fast_then_recovers_through_a_probe() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(2)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let client = client(SourcePolicy {
        breaker: BreakerPolicy {
            failure_threshold: 2,
            open_for: Duration::from_millis(200),
            ..BreakerPolicy::default()
        },
        ..policy()
    });
    let send = || client.get(server.uri()).send(in_secs(5));

    for _ in 0..2 {
        let error = send().await.unwrap_err();
        assert!(matches!(error, UpstreamError::Status { .. }), "{error:?}");
    }
    assert_eq!(client.breaker_state(), BreakerState::Open);

    // Open: fails without touching the upstream.
    let error = send().await.unwrap_err();
    assert!(matches!(error, UpstreamError::CircuitOpen), "{error:?}");
    assert_eq!(error.unavailable_reason(), UnavailableReason::UpstreamError);
    assert_eq!(server.received_requests().await.unwrap().len(), 2);

    tokio::time::sleep(Duration::from_millis(250)).await;
    assert_eq!(client.breaker_state(), BreakerState::HalfOpen);
    send().await.unwrap();
    assert_eq!(client.breaker_state(), BreakerState::Closed);
}

#[tokio::test]
async fn an_open_breaker_stops_retries() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(503))
        .expect(2)
        .mount(&server)
        .await;
    let client = client(SourcePolicy {
        breaker: BreakerPolicy {
            failure_threshold: 2,
            open_for: Duration::from_secs(60),
            ..BreakerPolicy::default()
        },
        ..retrying(5)
    });

    let error = client.get(server.uri()).send(in_secs(5)).await.unwrap_err();

    assert!(matches!(error, UpstreamError::CircuitOpen), "{error:?}");
}

#[tokio::test]
async fn client_errors_do_not_trip_the_breaker() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    let client = client(SourcePolicy {
        breaker: BreakerPolicy {
            failure_threshold: 1,
            open_for: Duration::from_secs(60),
            ..BreakerPolicy::default()
        },
        ..policy()
    });

    for _ in 0..3 {
        client.get(server.uri()).send(in_secs(5)).await.unwrap();
    }
    assert_eq!(client.breaker_state(), BreakerState::Closed);
}

#[tokio::test]
async fn a_timeout_from_the_callers_deadline_does_not_trip_the_breaker() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(2)))
        .mount(&server)
        .await;
    let client = client(SourcePolicy {
        timeout: Duration::from_secs(30),
        breaker: BreakerPolicy {
            failure_threshold: 1,
            open_for: Duration::from_secs(60),
            ..BreakerPolicy::default()
        },
        ..policy()
    });

    let error = client
        .get(server.uri())
        .send(Instant::now() + Duration::from_millis(100))
        .await
        .unwrap_err();

    assert!(matches!(error, UpstreamError::Timeout), "{error:?}");
    assert_eq!(client.breaker_state(), BreakerState::Closed);
}

#[tokio::test]
async fn a_timeout_from_the_policy_trips_the_breaker() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(2)))
        .mount(&server)
        .await;
    let client = client(SourcePolicy {
        timeout: Duration::from_millis(100),
        breaker: BreakerPolicy {
            failure_threshold: 1,
            open_for: Duration::from_secs(60),
            ..BreakerPolicy::default()
        },
        ..policy()
    });

    let error = client.get(server.uri()).send(in_secs(5)).await.unwrap_err();

    assert!(matches!(error, UpstreamError::Timeout), "{error:?}");
    assert_eq!(client.breaker_state(), BreakerState::Open);
}

#[tokio::test]
async fn an_absurd_retry_after_fails_without_panicking() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(
            ResponseTemplate::new(429).insert_header("retry-after", "18446744073709551615"),
        )
        .expect(1)
        .mount(&server)
        .await;

    let error = client(retrying(3))
        .get(server.uri())
        .send(in_secs(5))
        .await
        .unwrap_err();

    assert!(
        matches!(error, UpstreamError::RateLimited { retry_after: Some(d) } if d == Duration::from_secs(3_600)),
        "{error:?}"
    );
}

/// A server that completes the TCP handshake (the kernel does that) and then
/// never answers. Keep the listener alive for the test.
fn hanging_upstream() -> (std::net::TcpListener, String) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let uri = format!("http://{}/", listener.local_addr().unwrap());
    (listener, uri)
}

fn hung_breaker_client() -> UpstreamClient {
    client(SourcePolicy {
        connect_timeout: Duration::from_secs(30),
        timeout: Duration::from_secs(5),
        breaker: BreakerPolicy {
            failure_threshold: 2,
            open_for: Duration::from_secs(60),
            fair_window: Duration::from_secs(1),
        },
        ..policy()
    })
}

// Paused time: tokio jumps straight to each deadline while the socket hangs.
#[tokio::test(start_paused = true)]
async fn a_hung_upstream_cut_short_by_report_deadlines_still_trips_the_breaker() {
    let (_listener, uri) = hanging_upstream();
    let client = hung_breaker_client();

    for _ in 0..2 {
        // Each call has 2 s of a 6 s report left: less than the 5 s source
        // timeout, more than the 1 s fair window.
        let started = Instant::now();
        let error = client
            .get(&uri)
            .send(started + Duration::from_secs(2))
            .await
            .unwrap_err();
        assert!(matches!(error, UpstreamError::Timeout), "{error:?}");
        assert_eq!(started.elapsed(), Duration::from_secs(2));
    }

    assert_eq!(client.breaker_state(), BreakerState::Open);
}

#[tokio::test(start_paused = true)]
async fn attempts_cancelled_within_the_fair_window_do_not_count() {
    let (_listener, uri) = hanging_upstream();
    let client = hung_breaker_client();

    for _ in 0..5 {
        let error = client
            .get(&uri)
            .send(Instant::now() + Duration::from_millis(900))
            .await
            .unwrap_err();
        assert!(matches!(error, UpstreamError::Timeout), "{error:?}");
    }

    assert_eq!(client.breaker_state(), BreakerState::Closed);
}

#[tokio::test]
async fn bodies_are_capped_at_max_body_bytes() {
    let server = MockServer::start().await;
    Mock::given(path("/big"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![b'x'; 2048]))
        .mount(&server)
        .await;
    Mock::given(path("/fits"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![b'x'; 1024]))
        .mount(&server)
        .await;
    let client = client(SourcePolicy {
        max_body_bytes: 1024,
        ..policy()
    });

    let fits = client
        .get(format!("{}/fits", server.uri()))
        .send(in_secs(5))
        .await
        .unwrap();
    assert_eq!(fits.body().len(), 1024);

    let error = client
        .get(format!("{}/big", server.uri()))
        .send(in_secs(5))
        .await
        .unwrap_err();
    assert!(
        matches!(error, UpstreamError::BodyTooLarge { limit: 1024 }),
        "{error:?}"
    );
    assert_eq!(error.unavailable_reason(), UnavailableReason::UpstreamError);
    assert_eq!(client.breaker_state(), BreakerState::Closed);
}
