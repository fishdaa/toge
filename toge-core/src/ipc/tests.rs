use super::*;

#[test]
fn test_request_query_roundtrip() {
    let req = Request::Query(QueryRequest {
        id: 7,
        raw: "foo bar".into(),
        max_results: 100,
        offset: 0,
        format: OutputFormat::Default,
        highlight: false,
    });
    let bytes = req.encode();
    let decoded = Request::decode(&bytes).unwrap();
    assert_eq!(req, decoded);
}

#[test]
fn test_request_status_roundtrip() {
    let req = Request::Status;
    let bytes = req.encode();
    let decoded = Request::decode(&bytes).unwrap();
    assert_eq!(req, decoded);
}

#[test]
fn test_response_results_roundtrip() {
    let resp = Response::Results(ResultsResponse {
        id: 1,
        total_count: 42,
        total_size: 0,
        rows: vec![
            ResultRow {
                path: "/a.txt".into(),
                name: "a.txt".into(),
                parent: "/".into(),
                extension: "txt".into(),
                is_dir: false,
                size: 12,
                modified_unix: 1_700_000_000,
                created_unix: 1_700_000_000,
                accessed_unix: 1_700_000_000,
            },
            ResultRow {
                path: "/b.txt".into(),
                name: "b.txt".into(),
                parent: "/".into(),
                extension: "txt".into(),
                is_dir: false,
                size: 34,
                modified_unix: 1_700_000_001,
                created_unix: 1_700_000_001,
                accessed_unix: 1_700_000_001,
            },
        ],
    });
    let bytes = resp.encode();
    let decoded = Response::decode(&bytes).unwrap();
    assert_eq!(resp, decoded);
}

#[test]
fn test_response_status_roundtrip() {
    let resp = Response::Status(StatusResponse {
        indexed_count: 1234,
        status: DaemonStatus::Ready,
        status_message: "Indexed 1234 entries in 567ms".to_string(),
        watcher_healthy: true,
        watched_dir_count: 12,
        watch_failure_count: 1,
        watch_overflow_count: 2,
        watcher_log: vec![
            "12:00:00 create /downloads/movie.mkv".to_string(),
            "12:00:01 modify /downloads/movie.mkv".to_string(),
        ],
        last_updated_unix: 1_700_000_000,
        build_duration_ms: 567,
        watcher_backend: WatcherBackend::Inotify,
        watch_limit: Some(207_486),
    });
    let bytes = resp.encode();
    let decoded = Response::decode(&bytes).unwrap();
    assert_eq!(resp, decoded);
}

#[test]
fn test_decode_garbage_returns_error() {
    assert!(Response::decode(b"not a valid message").is_err());
}

#[test]
fn test_request_decode_rejects_invalid_format_byte() {
    let mut bytes = vec![1];
    bytes.extend_from_slice(&7u64.to_le_bytes());
    bytes.extend_from_slice(&3u64.to_le_bytes());
    bytes.extend_from_slice(b"foo");
    bytes.extend_from_slice(&10u64.to_le_bytes());
    bytes.extend_from_slice(&0u64.to_le_bytes());
    bytes.push(99);
    bytes.push(0);

    let err = Request::decode(&bytes).unwrap_err();
    assert_eq!(err, "missing format");
}

#[test]
fn test_response_decode_rejects_excessive_row_count() {
    let mut bytes = vec![1];
    bytes.extend_from_slice(&1u64.to_le_bytes());
    bytes.extend_from_slice(&0u64.to_le_bytes());
    bytes.extend_from_slice(&0u64.to_le_bytes());
    bytes.extend_from_slice(&((MAX_RESPONSE_PATHS + 1) as u64).to_le_bytes());

    let err = Response::decode(&bytes).unwrap_err();
    assert!(err.contains("too many rows"));
}

#[test]
fn test_response_decode_rejects_truncated_row_payload() {
    let mut bytes = vec![1];
    bytes.extend_from_slice(&1u64.to_le_bytes());
    bytes.extend_from_slice(&1u64.to_le_bytes());
    bytes.extend_from_slice(&10u64.to_le_bytes());
    bytes.extend_from_slice(&1u64.to_le_bytes());
    bytes.extend_from_slice(&5u64.to_le_bytes());
    bytes.extend_from_slice(b"abc");

    let err = Response::decode(&bytes).unwrap_err();
    assert_eq!(err, "missing row path");
}

#[test]
fn test_response_status_decode_supports_legacy_payload_without_watcher_log() {
    let message = "Indexed 1234 entries in 567ms";
    let mut bytes = vec![2];
    bytes.extend_from_slice(&1234u64.to_le_bytes()); // indexed_count
    bytes.push(DaemonStatus::Ready.to_u8()); // status
    bytes.extend_from_slice(&(message.len() as u64).to_le_bytes()); // status_message len
    bytes.extend_from_slice(message.as_bytes());
    bytes.push(1); // watcher_healthy
    bytes.extend_from_slice(&12u64.to_le_bytes()); // watched_dir_count
    bytes.extend_from_slice(&1u64.to_le_bytes()); // watch_failure_count
    bytes.extend_from_slice(&2u64.to_le_bytes()); // watch_overflow_count
    bytes.extend_from_slice(&1_700_000_000u64.to_le_bytes()); // last_updated_unix
    bytes.extend_from_slice(&567u64.to_le_bytes()); // build_duration_ms

    let decoded = Response::decode(&bytes).unwrap();
    assert_eq!(
        decoded,
        Response::Status(StatusResponse {
            indexed_count: 1234,
            status: DaemonStatus::Ready,
            status_message: "Indexed 1234 entries in 567ms".to_string(),
            watcher_healthy: true,
            watched_dir_count: 12,
            watch_failure_count: 1,
            watch_overflow_count: 2,
            watcher_log: vec![],
            last_updated_unix: 1_700_000_000,
            build_duration_ms: 567,
            watcher_backend: WatcherBackend::None,
            watch_limit: None,
        })
    );
}

#[test]
fn test_response_status_decode_supports_v2_payload_without_backend_or_limit() {
    let message = "Indexed 42 entries";
    let mut bytes = vec![2];
    bytes.extend_from_slice(&42u64.to_le_bytes()); // indexed_count
    bytes.push(DaemonStatus::Ready.to_u8());
    bytes.extend_from_slice(&(message.len() as u64).to_le_bytes());
    bytes.extend_from_slice(message.as_bytes());
    bytes.push(1); // watcher_healthy
    bytes.extend_from_slice(&5u64.to_le_bytes()); // watched_dir_count
    bytes.extend_from_slice(&0u64.to_le_bytes()); // watch_failure_count
    bytes.extend_from_slice(&0u64.to_le_bytes()); // watch_overflow_count
    bytes.extend_from_slice(&0u64.to_le_bytes()); // watcher_log_count
    bytes.extend_from_slice(&1_700_000_000u64.to_le_bytes()); // last_updated_unix
    bytes.extend_from_slice(&10u64.to_le_bytes()); // build_duration_ms

    let decoded = Response::decode(&bytes).unwrap();
    assert_eq!(
        decoded,
        Response::Status(StatusResponse {
            indexed_count: 42,
            status: DaemonStatus::Ready,
            status_message: message.to_string(),
            watcher_healthy: true,
            watched_dir_count: 5,
            watch_failure_count: 0,
            watch_overflow_count: 0,
            watcher_log: vec![],
            last_updated_unix: 1_700_000_000,
            build_duration_ms: 10,
            watcher_backend: WatcherBackend::None,
            watch_limit: None,
        })
    );
}

fn stream_request() -> StreamQueryRequest {
    StreamQueryRequest {
        query: QueryRequest {
            id: 42,
            raw: "foo".into(),
            max_results: 10,
            offset: 0,
            format: OutputFormat::Default,
            highlight: true,
        },
        order: StreamOrder::Index,
    }
}

#[test]
fn stream_request_and_events_roundtrip() {
    for order in [StreamOrder::Index, StreamOrder::Sorted] {
        let mut request = stream_request();
        request.order = order;
        let request = Request::StreamQuery(request);
        assert_eq!(Request::decode(&request.encode()).unwrap(), request);
        let mut truncated = request.encode();
        truncated.pop();
        assert!(Request::decode(&truncated).is_err());
    }
    for event in [
        StreamEvent::Rows {
            id: 42,
            rows: vec![],
        },
        StreamEvent::Done(StreamSummary {
            id: 42,
            total_count: 0,
            total_size: 0,
            returned_count: 0,
        }),
        StreamEvent::Error("bad query".into()),
    ] {
        assert_eq!(StreamEvent::decode(&event.encode()).unwrap(), event);
    }
    let oversized = encode_results(42, 0, 0, &[]);
    let mut oversized = oversized;
    oversized[25..33].copy_from_slice(&((STREAM_BATCH_SIZE + 1) as u64).to_le_bytes());
    assert!(
        StreamEvent::decode(&oversized)
            .unwrap_err()
            .contains("batch too large")
    );
}

#[test]
fn stream_client_requires_completion_and_validates_frames() {
    struct Connection {
        input: std::io::Cursor<Vec<u8>>,
        output: Vec<u8>,
    }
    impl std::io::Read for Connection {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            std::io::Read::read(&mut self.input, buf)
        }
    }
    impl std::io::Write for Connection {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.output.extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let request = stream_request();
    let summary = StreamSummary {
        id: 42,
        total_count: 0,
        total_size: 0,
        returned_count: 0,
    };
    let event = StreamEvent::Done(summary.clone()).encode();
    let frame = [&(event.len() as u64).to_le_bytes()[..], &event].concat();
    let mut connection = Connection {
        input: std::io::Cursor::new(frame.clone()),
        output: vec![],
    };
    assert_eq!(
        stream_query(&mut connection, &request, |_| Ok(())).unwrap(),
        summary
    );
    assert_eq!(
        Request::decode(&connection.output[8..]).unwrap(),
        Request::StreamQuery(request.clone())
    );
    for input in [
        vec![],
        frame[..frame.len() - 1].to_vec(),
        ((MAX_STREAM_FRAME_SIZE + 1) as u64).to_le_bytes().to_vec(),
    ] {
        let mut connection = Connection {
            input: std::io::Cursor::new(input),
            output: vec![],
        };
        assert!(stream_query(&mut connection, &request, |_| Ok(())).is_err());
    }
    let bad = StreamEvent::Done(StreamSummary { id: 99, ..summary }).encode();
    let mut connection = Connection {
        input: std::io::Cursor::new([&(bad.len() as u64).to_le_bytes()[..], &bad].concat()),
        output: vec![],
    };
    assert!(stream_query(&mut connection, &request, |_| Ok(())).is_err());
}

#[test]
fn run_history_requests_round_trip_and_bound_their_paths() {
    let record = |count: usize| Request::RecordRun {
        paths: vec!["/tmp/日本.txt".into(); count],
    };
    for request in [
        record(0),
        record(MAX_RECORDED_RUNS),
        Request::ClearRunHistory,
    ] {
        assert_eq!(Request::decode(&request.encode()).unwrap(), request);
    }
    assert!(Request::decode(&record(MAX_RECORDED_RUNS + 1).encode()).is_err());
    let mut trailing = record(1).encode();
    trailing.push(0);
    assert!(Request::decode(&trailing).is_err());
    assert!(Request::decode(&record(1).encode()[..12]).is_err());
}
