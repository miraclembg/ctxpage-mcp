use ctxpage_mcp::analyzer::{detect_format, html_to_markdown, query_json_path, summarize_content};
use ctxpage_mcp::checkpoint::{CheckpointUpdate, save_checkpoint};
use ctxpage_mcp::http::handle_connection;
use ctxpage_mcp::index::PageIndex;
use ctxpage_mcp::inspect::try_inspect_binary_file;
use ctxpage_mcp::mcp::McpServer;
use ctxpage_mcp::redact::{redact_text, redact_url_query};
use ctxpage_mcp::setup::{AgentKind, SetupOptions, run_setup};
use ctxpage_mcp::store::{PageStore, ReadOptions, StoreLimits, read_text_file_bounded};
use flate2::Compression;
use flate2::write::{GzEncoder, ZlibEncoder};
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static FUZZ_COUNTER: AtomicU64 = AtomicU64::new(0);

fn temp_dir(prefix: &str) -> PathBuf {
    let n = FUZZ_COUNTER.fetch_add(1, Ordering::Relaxed);
    let p = std::env::temp_dir().join(format!(
        "ctxpage-hardening-{prefix}-{}-{n}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).unwrap();
    p
}

struct XorShift64(u64);

impl XorShift64 {
    fn new(seed: u64) -> Self {
        Self(seed.max(1))
    }

    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn mutate(&mut self, seed: &[u8], max_len: usize) -> Vec<u8> {
        let mut out = seed.to_vec();
        let ops = 1 + (self.next() as usize % 8);
        for _ in 0..ops {
            let op = self.next() % 5;
            match op {
                0 if !out.is_empty() => {
                    // Bit flip
                    let idx = self.next() as usize % out.len();
                    let bit = 1u8 << (self.next() % 8);
                    out[idx] ^= bit;
                }
                1 if !out.is_empty() => {
                    // Replace byte with boundary/interesting value
                    const INTERESTING: [u8; 10] =
                        [0x00, 0x01, 0x7f, 0x80, 0xfe, 0xff, b'\r', b'\n', b'<', b'>'];
                    let idx = self.next() as usize % out.len();
                    out[idx] = INTERESTING[self.next() as usize % INTERESTING.len()];
                }
                2 if out.len() > 2 => {
                    // Truncate
                    let new_len = 1 + (self.next() as usize % out.len());
                    out.truncate(new_len);
                }
                3 if out.len() < max_len => {
                    // Insert random bytes
                    let idx = if out.is_empty() {
                        0
                    } else {
                        self.next() as usize % out.len()
                    };
                    let val = (self.next() & 0xff) as u8;
                    out.insert(idx, val);
                }
                4 if out.len() >= 4 => {
                    // Overwrite u32 with 0xFFFFFFFF or 0x80000000
                    let idx = self.next() as usize % (out.len() - 3);
                    let pat = if self.next().is_multiple_of(2) {
                        [0xff, 0xff, 0xff, 0xff]
                    } else {
                        [0x80, 0x00, 0x00, 0x00]
                    };
                    out[idx..idx + 4].copy_from_slice(&pat);
                }
                _ => {}
            }
        }
        out
    }
}

fn minimal_sqlite_seed() -> Vec<u8> {
    let mut db = vec![0u8; 4096];
    db[..16].copy_from_slice(b"SQLite format 3\0");
    db[16..18].copy_from_slice(&4096u16.to_be_bytes());
    db[18] = 1;
    db[19] = 1;
    db[21] = 64;
    db[22] = 32;
    db[23] = 32;
    db[28..32].copy_from_slice(&1u32.to_be_bytes());
    db[56..60].copy_from_slice(&1u32.to_be_bytes());
    db[100] = 0x0d; // leaf table page
    db
}

fn minimal_parquet_seed() -> Vec<u8> {
    // Minimal PAR1 + Thrift FileMetaData(version=2, num_rows=0) + footer_len + PAR1
    let footer = vec![
        0x15, 0x04, // field 1 (i32) = 2
        0x26, 0x00, // field 3 (i64) = 0
        0x00, // STOP
    ];
    let mut out = Vec::new();
    out.extend_from_slice(b"PAR1");
    out.extend_from_slice(&footer);
    out.extend_from_slice(&(footer.len() as u32).to_le_bytes());
    out.extend_from_slice(b"PAR1");
    out
}

fn minimal_pdf_seed() -> Vec<u8> {
    b"%PDF-1.5\n1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 >> endobj\n3 0 obj << /Type /Page /Parent 2 0 R /Contents 4 0 R >> endobj\n4 0 obj << >>\nstream\nBT (Hello Fuzz) Tj ET\nendstream\nendobj\n%%EOF\n".to_vec()
}

#[test]
fn fuzz_sqlite_binary_inspector_adversarial_and_mutations() {
    let dir = temp_dir("fuzz-sqlite");
    let db_path = dir.join("sample.sqlite");
    let wal_path = dir.join("sample.sqlite-wal");

    // 1. Verify companion -wal file detection
    let seed = minimal_sqlite_seed();
    std::fs::write(&db_path, &seed).unwrap();
    std::fs::write(&wal_path, vec![0x37u8; 128]).unwrap();
    let doc = try_inspect_binary_file(&db_path, 4 * 1024 * 1024)
        .unwrap()
        .expect("should detect SQLite");
    assert!(
        doc.text.contains("wal_bytes=128") && doc.text.contains("uncheckpointed WAL"),
        "expected WAL warning in SQLite header: {}",
        doc.text
    );
    let _ = std::fs::remove_file(&wal_path);

    // 2. Crafted cyclic interior B-tree page (points right_child & left_child back to page 1)
    let mut cyclic = minimal_sqlite_seed();
    cyclic[100] = 0x05; // interior table B-tree
    cyclic[103..105].copy_from_slice(&1u16.to_be_bytes());
    cyclic[108..112].copy_from_slice(&1u32.to_be_bytes()); // right child -> self
    cyclic[112..114].copy_from_slice(&200u16.to_be_bytes());
    cyclic[200..204].copy_from_slice(&1u32.to_be_bytes()); // left child -> self
    std::fs::write(&db_path, &cyclic).unwrap();
    let _ = try_inspect_binary_file(&db_path, 4 * 1024 * 1024);

    // 3. 300 deterministic mutated SQLite payloads must never panic or hang
    let mut rng = XorShift64::new(0x51a7_17e0_dead_beef);
    for i in 0..300 {
        let mut mutated = rng.mutate(&seed, 8192);
        if i % 3 == 0 && mutated.len() >= 16 {
            // Keep magic header intact so parser actually runs deep paths
            mutated[..16].copy_from_slice(b"SQLite format 3\0");
        }
        std::fs::write(&db_path, &mutated).unwrap();
        let _ = try_inspect_binary_file(&db_path, 4 * 1024 * 1024);
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn fuzz_parquet_thrift_inspector_adversarial_and_mutations() {
    let dir = temp_dir("fuzz-parquet");
    let pq_path = dir.join("sample.parquet");

    // 1. Deeply nested schema (200 nested GROUPs with num_children=1) must not OOM/slow down
    let mut nested_footer = vec![0x15, 0x04]; // version = 2
    // field 2 (list<struct> schema), size=15 + varint(200)
    nested_footer.push(0x19); // delta=+1 -> field 2, type=9 (list)
    nested_footer.push(0xfc); // size_nibble=15, elem_type=12 (struct)
    // varint(200) = 0xc8, 0x01
    nested_footer.push(0xc8);
    nested_footer.push(0x01);
    for _ in 0..200 {
        // SchemaElement: field 4 (name="g"), field 5 (num_children=1), STOP
        nested_footer.extend_from_slice(&[0x48, 0x01, b'g', 0x15, 0x02, 0x00]);
    }
    nested_footer.push(0x00); // FileMetaData STOP
    let mut deep_pq = Vec::new();
    deep_pq.extend_from_slice(b"PAR1");
    deep_pq.extend_from_slice(&nested_footer);
    deep_pq.extend_from_slice(&(nested_footer.len() as u32).to_le_bytes());
    deep_pq.extend_from_slice(b"PAR1");
    std::fs::write(&pq_path, &deep_pq).unwrap();
    let doc = try_inspect_binary_file(&pq_path, 4 * 1024 * 1024)
        .unwrap()
        .expect("should parse deeply nested Parquet");
    assert!(doc.text.contains("## Schema (200 elements)"));

    // 2. Overflowing 10th byte Thrift varint (> 1) must error cleanly, not overflow
    let bad_varint_footer = vec![
        0x15, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x02, 0x00,
    ];
    let mut bad_pq = Vec::new();
    bad_pq.extend_from_slice(b"PAR1");
    bad_pq.extend_from_slice(&bad_varint_footer);
    bad_pq.extend_from_slice(&(bad_varint_footer.len() as u32).to_le_bytes());
    bad_pq.extend_from_slice(b"PAR1");
    std::fs::write(&pq_path, &bad_pq).unwrap();
    assert!(try_inspect_binary_file(&pq_path, 4 * 1024 * 1024).is_err());

    // 3. 300 mutated Parquet footers must never panic
    let seed = minimal_parquet_seed();
    let mut rng = XorShift64::new(0x9a12_0e77_cafe_babe);
    for i in 0..300 {
        let mut mutated = rng.mutate(&seed, 2048);
        if i % 2 == 0 && mutated.len() >= 12 {
            mutated[..4].copy_from_slice(b"PAR1");
            let n = mutated.len();
            mutated[n - 4..].copy_from_slice(b"PAR1");
        }
        std::fs::write(&pq_path, &mutated).unwrap();
        let _ = try_inspect_binary_file(&pq_path, 4 * 1024 * 1024);
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn fuzz_pdf_inspector_adversarial_and_mutations() {
    let dir = temp_dir("fuzz-pdf");
    let pdf_path = dir.join("sample.pdf");

    // 1. Regression: truncated `stream\r\nendobj` without `endstream` (previously panicked on slice)
    let trunc_stream = b"%PDF-1.4\n1 0 obj <<>> stream\r\nendobj\n%%EOF";
    std::fs::write(&pdf_path, trunc_stream).unwrap();
    let _ = try_inspect_binary_file(&pdf_path, 1024 * 1024).unwrap();

    // 2. Regression: negative /N, negative /First, huge offsets in /ObjStm
    let bad_objstm = b"%PDF-1.5\n1 0 obj << /Type /ObjStm /N -5 /First -10 >>\nstream\n1 18446744073709551615 2 999999999999999999\nendstream\nendobj\n2 0 obj << /Type /ObjStm /N 10 /First 26 >>\nstream\n1 18446744073709551615 2 1\n<< /Title (X) >>\nendstream\nendobj\n%%EOF";
    std::fs::write(&pdf_path, bad_objstm).unwrap();
    let _ = try_inspect_binary_file(&pdf_path, 1024 * 1024).unwrap();

    // 3. Regression: u32 overflow in ToUnicode CMap beginbfrange (scalar & array forms)
    let bad_cmap = b"%PDF-1.4\n1 0 obj << >>\nstream\n1 beginbfrange\n<FFFFFFF0> <FFFFFFFF> <FFFFFFFA>\n<FFFFFFF0> <FFFFFFFF> [<0041> <0042>]\nendbfrange\nendstream\nendobj\n%%EOF";
    std::fs::write(&pdf_path, bad_cmap).unwrap();
    let _ = try_inspect_binary_file(&pdf_path, 1024 * 1024).unwrap();

    // 4. Regression: /Encrypt detection
    let encrypted_pdf =
        b"%PDF-1.7\n1 0 obj << /Filter /Standard /V 4 >> endobj\ntrailer << /Encrypt 1 0 R >>\n%%EOF";
    std::fs::write(&pdf_path, encrypted_pdf).unwrap();
    let doc = try_inspect_binary_file(&pdf_path, 1024 * 1024)
        .unwrap()
        .expect("should detect encrypted PDF");
    assert!(doc.text.contains("Encrypted: yes"), "{}", doc.text);

    // 5. Zlib decompression bomb inside PDF /FlateDecode stream is bounded by max_bytes
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::best());
    let zero_chunk = vec![b'A'; 64 * 1024];
    for _ in 0..32 {
        enc.write_all(&zero_chunk).unwrap();
    }
    let bomb = enc.finish().unwrap();
    let mut bomb_pdf = Vec::new();
    bomb_pdf.extend_from_slice(b"%PDF-1.4\n1 0 obj << /Filter /FlateDecode >>\nstream\n");
    bomb_pdf.extend_from_slice(&bomb);
    bomb_pdf.extend_from_slice(b"\nendstream\nendobj\n%%EOF");
    std::fs::write(&pdf_path, &bomb_pdf).unwrap();
    let _ = try_inspect_binary_file(&pdf_path, 64 * 1024).unwrap();

    // 6. 300 deterministic mutated PDF payloads must never panic
    let seed = minimal_pdf_seed();
    let mut rng = XorShift64::new(0x00df_1337_abcd_0001);
    for i in 0..300 {
        let mut mutated = rng.mutate(&seed, 4096);
        if i % 2 == 0 && mutated.len() >= 8 {
            mutated[..8].copy_from_slice(b"%PDF-1.5");
        }
        std::fs::write(&pdf_path, &mutated).unwrap();
        let _ = try_inspect_binary_file(&pdf_path, 256 * 1024);
    }

    let _ = std::fs::remove_dir_all(&dir);
}

fn send_http(raw: &[u8], server: &mut McpServer, token: Option<&str>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let payload = raw.to_vec();
    let client = std::thread::spawn(move || {
        let mut s = TcpStream::connect(addr).unwrap();
        let _ = s.write_all(&payload);
        let _ = s.shutdown(std::net::Shutdown::Write);
        let mut resp = String::new();
        let _ = s.read_to_string(&mut resp);
        resp
    });
    let (stream, _) = listener.accept().unwrap();
    let _ = handle_connection(stream, server, token);
    client.join().unwrap()
}

#[test]
fn hardening_http_smuggling_oom_origin_session_and_batch_limits() {
    let dir = temp_dir("http-hardening");
    let store = PageStore::open(&dir).unwrap();
    let mut server = McpServer::new(store, false);

    // 1. Oversized request line without newline -> 414 without OOM
    let long_req_line = format!("GET /{} HTTP/1.1\r\n\r\n", "a".repeat(20_000));
    let r1 = send_http(long_req_line.as_bytes(), &mut server, None);
    assert!(r1.starts_with("HTTP/1.1 414"), "{r1}");

    // 2. Oversized single header line -> 431
    let long_hdr = format!(
        "GET /health HTTP/1.1\r\nX-Big: {}\r\n\r\n",
        "x".repeat(20_000)
    );
    let r2 = send_http(long_hdr.as_bytes(), &mut server, None);
    assert!(r2.starts_with("HTTP/1.1 431"), "{r2}");

    // 3. Conflicting Content-Length headers -> 400 (request smuggling guard)
    let conflict_cl = "POST /mcp HTTP/1.1\r\nContent-Length: 2\r\nContent-Length: 5\r\n\r\n{}";
    let r3 = send_http(conflict_cl.as_bytes(), &mut server, None);
    assert!(r3.starts_with("HTTP/1.1 400"), "{r3}");

    // 4. Transfer-Encoding -> 501 Not Implemented
    let chunked = "POST /mcp HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n";
    let r4 = send_http(chunked.as_bytes(), &mut server, None);
    assert!(r4.starts_with("HTTP/1.1 501"), "{r4}");

    // 5. Forged 60 MiB Content-Length + immediate EOF -> 400 Truncated (no 60 MiB alloc)
    let fake_huge = "POST /mcp HTTP/1.1\r\nContent-Length: 60000000\r\n\r\n{}";
    let r5 = send_http(fake_huge.as_bytes(), &mut server, None);
    assert!(r5.starts_with("HTTP/1.1 400"), "{r5}");

    // 6. Malformed Mcp-Session-Id (spaces / control / >128 chars) -> 400
    let bad_sid = format!(
        "GET /health HTTP/1.1\r\nMcp-Session-Id: {}\r\n\r\n",
        "a".repeat(200)
    );
    let r6 = send_http(bad_sid.as_bytes(), &mut server, None);
    assert!(r6.starts_with("HTTP/1.1 400"), "{r6}");
    let space_sid = "GET /health HTTP/1.1\r\nMcp-Session-Id: bad sid\r\n\r\n";
    let r6b = send_http(space_sid.as_bytes(), &mut server, None);
    assert!(r6b.starts_with("HTTP/1.1 400"), "{r6b}");

    // 7. Strict Origin port validation (`[::1]:`, `localhost:99999` rejected; `[::1]:8787` allowed)
    let bad_v6 = "GET /health HTTP/1.1\r\nOrigin: http://[::1]:\r\n\r\n";
    assert!(send_http(bad_v6.as_bytes(), &mut server, None).starts_with("HTTP/1.1 403"));
    let bad_port = "GET /health HTTP/1.1\r\nOrigin: http://localhost:99999\r\n\r\n";
    assert!(send_http(bad_port.as_bytes(), &mut server, None).starts_with("HTTP/1.1 403"));
    let ok_v6 = "GET /health HTTP/1.1\r\nOrigin: http://[::1]:8787\r\n\r\n";
    let r7 = send_http(ok_v6.as_bytes(), &mut server, None);
    assert!(r7.starts_with("HTTP/1.1 200"), "{r7}");
    assert!(r7.contains("X-Content-Type-Options: nosniff"), "{r7}");
    assert!(r7.contains("Cache-Control: no-store"), "{r7}");

    // 8. JSON-RPC batch > 64 items rejected with -32600
    let big_batch: Vec<Value> = (0..65)
        .map(|i| json!({"jsonrpc": "2.0", "id": i, "method": "ping"}))
        .collect();
    let batch_reply = server
        .handle_raw_json(&serde_json::to_string(&big_batch).unwrap())
        .unwrap();
    assert_eq!(batch_reply["error"]["code"], -32600);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn hardening_store_bombs_traversal_single_line_cap_inline_redact_and_perms() {
    let dir = temp_dir("store-hardening");

    // 1. Gzip bomb rejected cleanly by read_text_file_bounded
    let gz_path = dir.join("bomb.log.gz");
    {
        let mut gz = GzEncoder::new(Vec::new(), Compression::best());
        let block = vec![b'0'; 64 * 1024];
        for _ in 0..8 {
            gz.write_all(&block).unwrap();
        }
        std::fs::write(&gz_path, gz.finish().unwrap()).unwrap();
    }
    let gz_err = read_text_file_bounded(&gz_path, 32 * 1024).unwrap_err();
    assert!(gz_err.contains("exceeds max ingest limit"), "{gz_err}");

    // 2. Single-line minified 300 KB JSON read respects max_tokens=150 across slice/tail/grep
    let mut store = PageStore::open_with_limits(
        &dir,
        StoreLimits {
            redact_secrets: true,
            ..Default::default()
        },
    )
    .unwrap();
    let huge_single_line = format!("{{\"data\":\"{}\"}}", "x".repeat(300_000));
    let ing = store
        .ingest(&huge_single_line, "minified.json", Some("json"))
        .unwrap();
    let slice = store
        .read_page(
            &ing.page.id,
            &ReadOptions {
                start_line: Some(1),
                end_line: Some(1),
                max_tokens: 150,
                ..Default::default()
            },
        )
        .unwrap();
    assert!(slice.truncated, "single-line read must truncate");
    assert!(
        slice.delivered_tokens <= 200,
        "delivered_tokens={} blew max_tokens=150",
        slice.delivered_tokens
    );

    let tail_slice = store
        .read_page(
            &ing.page.id,
            &ReadOptions {
                tail_lines: Some(1),
                max_tokens: 150,
                ..Default::default()
            },
        )
        .unwrap();
    assert!(tail_slice.truncated);
    assert!(tail_slice.delivered_tokens <= 200);

    let grep_slice = store
        .read_page(
            &ing.page.id,
            &ReadOptions {
                grep: Some("xxxx"),
                max_tokens: 150,
                ..Default::default()
            },
        )
        .unwrap();
    assert!(grep_slice.truncated);
    assert!(grep_slice.delivered_tokens <= 200);

    // 3. Inline page_exec with --redact-secrets masks short secret output
    let mut srv = McpServer::new(store, true);
    let secret_tok = "ghp_1234567890abcdefghijklmnopQRSTUV";
    let exec_req = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {
            "name": "page_exec",
            "arguments": {
                "command": format!("echo {secret_tok}"),
                "inline_max_tokens": 500
            }
        }
    });
    let exec_resp = srv.handle_raw_json(&exec_req.to_string()).unwrap();
    let text = exec_resp["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        !text.contains(secret_tok),
        "inline exec leaked secret: {text}"
    );
    assert!(text.contains("[REDACTED:GITHUB_TOKEN:"), "{text}");

    // 4. redact_url_query & redact_text idempotency
    let url = "https://api.example.com/v1?token=super_secret_12345&page=1";
    let once = redact_url_query(url);
    let twice = redact_url_query(&once);
    assert_eq!(once, twice);
    assert!(!once.contains("super_secret_12345"));
    let t_once = redact_text(&format!("Authorization: Bearer {secret_tok}")).text;
    let t_twice = redact_text(&t_once).text;
    assert_eq!(t_once, t_twice);

    // 5. Checkpoint durable write & Unix permissions check (0700 dirs, 0600 files)
    let _ = save_checkpoint(
        &dir,
        &CheckpointUpdate {
            session: "../../weird/session".to_string(),
            goal: Some("Verify permissions".to_string()),
            ..Default::default()
        },
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let root_mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        let pages_mode = std::fs::metadata(dir.join("pages"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        let manifest_mode = std::fs::metadata(dir.join("manifest.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(root_mode, 0o700);
        assert_eq!(pages_mode, 0o700);
        assert_eq!(manifest_mode, 0o600);
    }

    // 6. Tampered manifest.json with path traversal key is rejected on open
    let bad_dir = temp_dir("bad-manifest");
    std::fs::create_dir_all(bad_dir.join("pages")).unwrap();
    std::fs::write(
        bad_dir.join("manifest.json"),
        r#"{
  "schema_version": 1,
  "pages": {
    "../../etc/passwd": {
      "id": "../../etc/passwd",
      "label": "evil",
      "format": "text",
      "sha256": "0000",
      "raw_bytes": 1,
      "compressed_bytes": 1,
      "raw_tokens": 1,
      "line_count": 1,
      "chunk_count": 1,
      "created_unix_ms": 1,
      "summary": "x"
    }
  },
  "total_ingested_pages": 1,
  "total_raw_tokens_ever": 1,
  "total_delivered_tokens_ever": 0
}"#,
    )
    .unwrap();
    let err = match PageStore::open(&bad_dir) {
        Ok(_) => panic!("expected tampered manifest to be rejected"),
        Err(e) => e,
    };
    assert!(err.contains("Invalid page_id"), "{err}");

    // 7. Zlib bomb planted in pages/<id>.zlib is rejected by bounded decompressor (no OOM)
    let bomb_dir = temp_dir("zlib-bomb");
    let mut bstore = PageStore::open(&bomb_dir).unwrap();
    let bing = bstore.ingest("normal content\n", "ok.txt", None).unwrap();
    let mut zenc = ZlibEncoder::new(Vec::new(), Compression::best());
    let mb = vec![b'Z'; 1024 * 1024];
    for _ in 0..130 {
        zenc.write_all(&mb).unwrap();
    }
    let zbomb = zenc.finish().unwrap();
    std::fs::write(
        bomb_dir
            .join("pages")
            .join(format!("{}.zlib", bing.page.id)),
        &zbomb,
    )
    .unwrap();
    let load_err = bstore.load_raw(&bing.page.id).unwrap_err();
    assert!(load_err.contains("exceeds safety limit"), "{load_err}");
    let fsck_rep = bstore.fsck(false).unwrap();
    assert_eq!(fsck_rep.sha256_mismatches, vec![bing.page.id]);

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&bad_dir);
    let _ = std::fs::remove_dir_all(&bomb_dir);
}

#[test]
fn fuzz_setup_yaml_jsonc_and_analyzers_no_panic() {
    let dir = temp_dir("fuzz-setup-analyzers");
    let mut rng = XorShift64::new(0xfeed_face_1234_5678);

    // 1. Mutated YAML configs fed to Hermes & Goose setup must never panic
    let yaml_seed = b"model: test\nmcp_servers:\n  other:\n    command: \"x\"\n    args: []\nextensions:\n  dev:\n    cmd: \"y\"\n";
    for _ in 0..100 {
        let mutated = rng.mutate(yaml_seed, 512);
        let text = String::from_utf8_lossy(&mutated).into_owned();
        let h = dir.join("h");
        let _ = std::fs::create_dir_all(h.join(".hermes"));
        let _ = std::fs::write(h.join(".hermes/config.yaml"), &text);
        let _ = run_setup(&SetupOptions {
            home: h.clone(),
            binary_path: "/usr/local/bin/ctxpage-mcp".to_string(),
            agents: vec![AgentKind::Hermes],
            allow_exec: false,
            with_hooks: false,
            dry_run: false,
            remove: false,
            no_backup: true,
        });
    }

    // 2. Adversarial text inputs across analyzers, indexer, JSONPath, HTML-to-Markdown, redactor
    let seeds: &[&[u8]] = &[
        b"<html><script>alert(1)</script><pre>  code  </pre><p>&amp;lt;tag&amp;gt;</p></html>",
        b"{\"log\":{\"entries\":[{\"request\":{\"method\":\"GET\",\"url\":\"https://x/a?token=abc\"},\"response\":{\"status\":500,\"content\":{\"text\":\"{\\\"err\\\":1}\"}}}]}}",
        b"diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -1 +1 @@\n-old\n+new\n",
        b"2026-01-01T00:00:00Z ERROR [db] failed id=550e8400-e29b-41d4-a716-446655440000 ip=10.0.0.1\n",
        b"```rust\n# not a heading\nfn foo() {}\n```\n# real heading\n",
    ];
    for seed in seeds {
        for _ in 0..40 {
            let mutated = rng.mutate(seed, 2048);
            let s = String::from_utf8_lossy(&mutated);
            let fmt = detect_format(&s, "fuzz.txt", None);
            let _ = summarize_content(&s, fmt, "fuzz.txt");
            let _ = html_to_markdown(&s);
            let _ = query_json_path(&s, "log.entries.*.response.status");
            let _ = redact_text(&s);
            let _ = PageIndex::build("pg_fuzz00000001", &s);
        }
    }

    // 3. Final audit regressions: UTF-8 duration spec, inline hook redaction, HTML link scheme filter
    assert!(ctxpage_mcp::store::parse_duration_spec("7日").is_err());
    assert!(ctxpage_mcp::store::parse_duration_spec("é").is_err());
    let md = html_to_markdown(
        r#"<a href="JavaScript:alert(1)">Click</a> <a href="DATA:text/html,x">Blob</a>"#,
    );
    assert!(!md.to_ascii_lowercase().contains("javascript:"), "{md}");
    assert!(!md.to_ascii_lowercase().contains("data:"), "{md}");

    let hook_dir = temp_dir("hook-inline-redact");
    let mut hstore = PageStore::open_with_limits(
        &hook_dir,
        StoreLimits {
            redact_secrets: true,
            ..Default::default()
        },
    )
    .unwrap();
    let tok = "ghp_1234567890abcdefghijklmnopQRSTUV";
    let hout =
        ctxpage_mcp::hook::process_hook_input(&mut hstore, &format!("token={tok}\n"), 500, None)
            .unwrap();
    assert!(!hout.paged);
    assert!(
        !hout.output.contains(tok),
        "inline hook leaked secret: {}",
        hout.output
    );
    assert!(
        hout.output.contains("[REDACTED:GITHUB_TOKEN:"),
        "{}",
        hout.output
    );

    let _ = std::fs::remove_dir_all(&hook_dir);
    let _ = std::fs::remove_dir_all(&dir);
}
