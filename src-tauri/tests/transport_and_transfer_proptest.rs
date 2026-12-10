// Author: Liz
// Property-based test suite for transport, framing, SSH/RDP/external launch,
// SFTP/transfer invariants, container parsing, and WebView2 compatibility.
// Covers: PBT-1.1, PBT-3.1, PBT-3.2, PBT-3.3, PBT-3.4, PBT-4.1, PBT-4.2, PBT-5.3, PBT-8.1
// (PBT-4.3 white-box TransferExecutionScheduler conservation runs in services::transfer_queue::tests::pbt_scheduler).
use base64::{engine::general_purpose::STANDARD as BASE64_STANDARD, Engine as _};
use proptest::prelude::*;
use ring::hmac;
use russh::keys::{self, PublicKey};
use zterm_lib::{
    models::session::{effective_rdp_username, AuthMode, RdpOptions, SavedSession, SessionType},
    services::{
        external_launch_service::{
            external_ssh_channel_policy_for_username, parse_external_file_transfer_launch_args,
            parse_external_ssh_launch_args, ExternalFileTransferProtocol, ExternalSshChannelPolicy,
        },
        rdp_service::{build_rdp_file_content, rdp_password_credential_target},
        sftp_service::{
            numbered_conflict_candidate_name, transfer_publish::rename_payload,
        },
        ssh_container_service::parse_container_ps_output,
        ssh_host_key::recorded_host_keys,
        ssh_openssh_config::config_arguments,
        terminal_output_dispatcher::{
            encode_binary_terminal_frame, FlushedTerminalPayload, TerminalOutputBatcher,
            TERMINAL_BINARY_FRAME_FLAG_RAW, TERMINAL_BINARY_FRAME_FLAG_UTF8,
            TERMINAL_BINARY_FRAME_HEADER_BYTES,
        },
        terminal_output_flow::TerminalOutputReservation,
        terminal_utf8::TerminalUtf8Decoder,
        transfer_resume::binding,
    },
};

fn test_ed25519_key(seed: u8) -> PublicKey {
    keys::PrivateKey::new(
        keys::ssh_key::private::Ed25519Keypair::from_seed(&[seed; 32]).into(),
        "proptest",
    )
    .expect("test ed25519 key should generate")
    .public_key()
    .clone()
}

fn hashed_known_host_pattern(host: &str, port: u16, salt: &[u8]) -> String {
    let host_port = if port == 22 {
        host.to_owned()
    } else {
        format!("[{host}]:{port}")
    };
    let key = hmac::Key::new(hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, salt);
    let tag = hmac::sign(&key, host_port.as_bytes());
    format!(
        "|1|{}|{}",
        BASE64_STANDARD.encode(salt),
        BASE64_STANDARD.encode(tag.as_ref())
    )
}

fn rdp_session(host: &str, port: u16, username: &str, domain: Option<String>) -> SavedSession {
    SavedSession {
        id: "rdp-pbt".to_string(),
        name: "RDP".to_string(),
        session_type: SessionType::Rdp,
        group_id: None,
        host: host.to_string(),
        port,
        username: username.to_string(),
        auth_mode: AuthMode::Password,
        credential_ref: Some("credential:rdp".to_string()),
        description: None,
        tags: Vec::new(),
        sort_order: 0,
        created_at_ms: 1,
        updated_at_ms: 1,
        last_used_at_ms: None,
        ssh_options: None,
        rdp_options: Some(RdpOptions {
            domain,
            width: 1280,
            height: 720,
            color_depth: 32,
            redirect_clipboard: true,
            fullscreen: false,
        }),
        local_options: None,
        ftp_options: None,
    }
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 64,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    // PBT-1.1a: TerminalUtf8Decoder chunk-split invariance against String::from_utf8_lossy oracle
    #[test]
    fn pbt_1_1_utf8_decoder_split_invariance(
        bytes in prop::collection::vec(any::<u8>(), 0..256),
        mut cuts in prop::collection::vec(0usize..256, 0..24),
    ) {
        cuts.sort_unstable();
        cuts.dedup();
        let mut decoder = TerminalUtf8Decoder::default();
        let mut out = String::new();
        let mut pos = 0usize;
        for cut in cuts {
            let end = cut.min(bytes.len());
            if end >= pos {
                out.push_str(&decoder.decode(&bytes[pos..end]));
                prop_assert!(decoder.pending_len() <= 3);
                pos = end;
            }
        }
        out.push_str(&decoder.decode(&bytes[pos..]));
        out.push_str(&decoder.finish());
        prop_assert_eq!(decoder.pending_len(), 0);
        let expected = String::from_utf8_lossy(&bytes);
        prop_assert_eq!(out.as_str(), expected.as_ref());
    }

    // PBT-1.1b: Binary terminal frame header/flags/payload round-trip & TerminalOutputBatcher
    // UTF-8 fast-path vs 0x18/trailing-'*'/invalid-UTF-8 raw-binary invariants
    #[test]
    fn pbt_1_1_binary_frame_roundtrip_and_batcher_utf8_vs_raw_invariants(
        generation in any::<u64>(),
        sequence in any::<u64>(),
        is_raw in any::<bool>(),
        payload in prop::collection::vec(any::<u8>(), 0..512),
        safe_utf8 in "[a-zA-Z0-9 _\\-中🚀\r\n]{1,128}",
    ) {
        let flags = if is_raw {
            TERMINAL_BINARY_FRAME_FLAG_RAW
        } else {
            TERMINAL_BINARY_FRAME_FLAG_UTF8
        };
        let frame = encode_binary_terminal_frame(generation, sequence, flags, &payload);
        prop_assert_eq!(frame.len(), TERMINAL_BINARY_FRAME_HEADER_BYTES + payload.len());
        prop_assert_eq!(u64::from_le_bytes(frame[0..8].try_into().unwrap()), generation);
        prop_assert_eq!(u64::from_le_bytes(frame[8..16].try_into().unwrap()), sequence);
        prop_assert_eq!(frame[16], flags);
        prop_assert_eq!(&frame[17..24], &[0u8; 7]);
        prop_assert_eq!(&frame[24..], payload.as_slice());

        let flow = TerminalOutputReservation {
            generation: generation.max(1),
            sequence: sequence.max(1),
        };

        // Pure UTF-8 without 0x18 and without trailing '*' takes the UTF-8 fast path.
        let mut batcher = TerminalOutputBatcher::default();
        batcher.push(
            "utf8-rt".to_string(),
            String::new(),
            safe_utf8.as_bytes().to_vec(),
            flow,
        );
        let flushed = batcher.flush_runtime("utf8-rt").expect("utf8 flush");
        prop_assert_eq!(&flushed.payload, &FlushedTerminalPayload::Utf8(safe_utf8.clone()));
        let bin = flushed.to_binary_frame();
        prop_assert_eq!(bin[16], TERMINAL_BINARY_FRAME_FLAG_UTF8);
        prop_assert_eq!(&bin[24..], safe_utf8.as_bytes());
        let evt = flushed.into_event();
        prop_assert_eq!(evt.data, safe_utf8.clone());
        prop_assert!(evt.data_base64.is_empty());

        // Trailing '*' forces Raw payload.
        let mut star_bytes = safe_utf8.as_bytes().to_vec();
        star_bytes.push(b'*');
        batcher.push("star-rt".to_string(), String::new(), star_bytes.clone(), flow);
        let star_flushed = batcher.flush_runtime("star-rt").expect("star flush");
        prop_assert_eq!(&star_flushed.payload, &FlushedTerminalPayload::Raw(star_bytes.clone()));
        prop_assert_eq!(star_flushed.to_binary_frame()[16], TERMINAL_BINARY_FRAME_FLAG_RAW);

        // Invalid UTF-8 forces Raw payload.
        let mut bad_utf8 = safe_utf8.as_bytes().to_vec();
        bad_utf8.extend_from_slice(&[0xff, 0xfe]);
        batcher.push("bad-rt".to_string(), String::new(), bad_utf8.clone(), flow);
        let bad_flushed = batcher.flush_runtime("bad-rt").expect("bad utf8 flush");
        prop_assert_eq!(&bad_flushed.payload, &FlushedTerminalPayload::Raw(bad_utf8));

        // 0x18 (ZDLE) forces Raw payload AND latches follow-up pure UTF-8 chunks as Raw.
        let mut zdle_bytes = safe_utf8.as_bytes().to_vec();
        zdle_bytes.push(0x18);
        batcher.push("zdle-rt".to_string(), String::new(), zdle_bytes.clone(), flow);
        let z1 = batcher.flush_runtime("zdle-rt").expect("zdle flush");
        prop_assert_eq!(&z1.payload, &FlushedTerminalPayload::Raw(zdle_bytes));

        batcher.push(
            "zdle-rt".to_string(),
            String::new(),
            safe_utf8.as_bytes().to_vec(),
            flow,
        );
        let z2 = batcher.flush_runtime("zdle-rt").expect("latched flush");
        prop_assert_eq!(
            &z2.payload,
            &FlushedTerminalPayload::Raw(safe_utf8.as_bytes().to_vec())
        );
    }

    // PBT-3.1: ssh_host_key fail-closed on @revoked & <3-field corrupted lines,
    // !negation dominance, real HMAC-SHA1 |1|salt|hash matching, and key mismatch
    #[test]
    fn pbt_3_1_ssh_host_key_fail_closed_hashed_matching_and_mismatch(
        label in "[a-z][a-z0-9-]{0,12}",
        tld in "[a-z]{2,6}",
        port in prop_oneof![Just(22u16), 23u16..=65535u16],
        salt in prop::collection::vec(any::<u8>(), 4..24),
        seed_a in 1u8..=120u8,
        seed_b in 121u8..=250u8,
    ) {
        let host = format!("{label}.{tld}");
        let other_host = format!("other-{label}.{tld}");
        let key_a = test_ed25519_key(seed_a);
        let key_b = test_ed25519_key(seed_b);
        let key_a_str = key_a.to_openssh().expect("openssh key a");

        // Fail-closed on @revoked and <3-field corrupted lines.
        let revoked = format!("@revoked {host} {key_a_str}\n");
        prop_assert!(recorded_host_keys(&revoked, &host, port).is_err());
        let two_fields = format!("{host} ssh-ed25519\n");
        prop_assert!(recorded_host_keys(&two_fields, &host, port).is_err());
        let one_field = format!("{host}\n");
        prop_assert!(recorded_host_keys(&one_field, &host, port).is_err());

        // !negation dominance regardless of pattern order.
        let wildcard = if port == 22 {
            format!("*.{tld}")
        } else {
            format!("[*.{tld}]:{port}")
        };
        let exact = if port == 22 {
            host.clone()
        } else {
            format!("[{host}]:{port}")
        };
        let neg_entry = format!("!{exact},{wildcard} {key_a_str}\n");
        prop_assert!(recorded_host_keys(&neg_entry, &host, port).expect("parse").is_empty());
        prop_assert_eq!(recorded_host_keys(&neg_entry, &other_host, port).expect("parse").len(), 1);

        // Real HMAC-SHA1 hashed |1|salt|hash entry matches exact host:port and rejects mismatches.
        let hashed = hashed_known_host_pattern(&host, port, &salt);
        let hashed_content = format!("{hashed} {key_a_str}\n");
        let matched = recorded_host_keys(&hashed_content, &host, port).expect("hashed parse");
        prop_assert_eq!(matched.len(), 1);
        prop_assert_eq!(matched[0].1.key_data(), key_a.key_data());
        prop_assert_ne!(matched[0].1.key_data(), key_b.key_data());
        prop_assert!(
            recorded_host_keys(&hashed_content, &other_host, port)
                .expect("hashed other host")
                .is_empty()
        );
        let other_port = if port == 22 { 2222 } else { 22 };
        prop_assert!(
            recorded_host_keys(&hashed_content, &host, other_port)
                .expect("hashed other port")
                .is_empty()
        );
    }

    // PBT-3.2: ssh_openssh_config zero option injection (-o...), port 1..=65535, IPv6 bracketing
    #[test]
    fn pbt_3_2_ssh_openssh_config_option_injection_port_and_ipv6(
        user in "[a-zA-Z0-9._-]{1,12}",
        opt_value in "[a-zA-Z0-9=/:._-]{1,16}",
        seg1 in 0u16..=0xffffu16,
        seg2 in 0u16..=0xffffu16,
        port in 1u16..=65535u16,
    ) {
        // Option injection via -o... must always be rejected.
        let injected = format!("-oProxyCommand={opt_value}");
        let user_injected = format!("{user}@{injected}");
        prop_assert!(config_arguments(&injected).is_err());
        prop_assert!(config_arguments(&user_injected).is_err());

        // IPv6 bracketed host with explicit port must unbracket cleanly after `--`.
        let ipv6 = format!("2001:db8:{seg1:x}::{seg2:x}");
        let target = format!("{user}@[{ipv6}]:{port}");
        let args = config_arguments(&target).expect("valid IPv6 target");
        prop_assert_eq!(args[0].as_str(), "-G");
        let sep = args.iter().rposition(|arg| arg == "--").expect("separator");
        prop_assert_eq!(sep + 2, args.len());
        prop_assert_eq!(args[sep + 1].as_str(), ipv6.as_str());
        prop_assert!(args.windows(2).any(|w| w[0] == "-l" && w[1] == user));
        prop_assert!(args.windows(2).any(|w| w[0] == "-p" && w[1] == port.to_string()));
    }

    // PBT-3.3: external_launch_service URI/CLI parsing totality & gateway channel policy
    #[test]
    fn pbt_3_3_external_launch_parsing_totality_and_uri_roundtrip(
        fuzz_args in prop::collection::vec(".{0,48}", 0..8),
        proto in prop_oneof![
            Just(("ftp", ExternalFileTransferProtocol::Ftp, 21u16)),
            Just(("sftp", ExternalFileTransferProtocol::Sftp, 22u16)),
        ],
        user in "[a-z][a-z0-9._-]{0,12}",
        pass in "[a-zA-Z0-9._-]{1,16}",
        host in "[a-z][a-z0-9-]{0,10}\\.[a-z]{2,5}",
        port in 1u16..=65535u16,
        dir in "[a-z0-9_-]{1,12}",
    ) {
        // Totality: arbitrary argv never panics in either parser.
        let mut argv = vec!["zterm.exe".to_string()];
        argv.extend(fuzz_args);
        let _ = parse_external_ssh_launch_args(argv.clone());
        let _ = parse_external_file_transfer_launch_args(argv);

        // Valid FTP/SFTP URI round-trips cleanly.
        let (scheme, expected_proto, _default_port) = proto;
        let uri = format!("{scheme}://{user}:{pass}@{host}:{port}/{dir}");
        let parsed = parse_external_file_transfer_launch_args(["zterm.exe", &uri])
            .expect("valid URI should parse")
            .expect("should produce file transfer request");
        prop_assert_eq!(parsed.protocol, expected_proto);
        prop_assert_eq!(parsed.host, host.clone());
        prop_assert_eq!(parsed.port, port);
        prop_assert_eq!(parsed.username, user.clone());
        prop_assert_eq!(parsed.password.as_deref(), Some(pass.as_str()));
        prop_assert_eq!(parsed.remote_path, format!("/{dir}"));

        // Gateway b64>> username maps to SingleChannel; regular username maps to MultiChannel.
        let gateway_payload = BASE64_STANDARD.encode(format!("{user}@{host}:ssh2"));
        let gateway_user = format!("b64>>{gateway_payload}");
        prop_assert_eq!(
            external_ssh_channel_policy_for_username(&gateway_user),
            ExternalSshChannelPolicy::SingleChannel
        );
        prop_assert_eq!(
            external_ssh_channel_policy_for_username(&user),
            ExternalSshChannelPolicy::MultiChannel
        );
    }

    // PBT-3.4: rdp_service effective_rdp_username domain idempotence & IPv6 full-address bracketing
    #[test]
    fn pbt_3_4_rdp_domain_idempotence_and_ipv6_full_address(
        domain in "[A-Z][A-Z0-9]{1,8}",
        user in "[a-z][a-z0-9._-]{1,12}",
        seg1 in 0u16..=0xffffu16,
        seg2 in 0u16..=0xffffu16,
        port in 1u16..=65535u16,
    ) {
        let options = RdpOptions {
            domain: Some(domain.clone()),
            width: 1280,
            height: 720,
            color_depth: 32,
            redirect_clipboard: true,
            fullscreen: false,
        };
        let once = effective_rdp_username(&user, Some(&options)).expect("username");
        let twice = effective_rdp_username(&once, Some(&options)).expect("idempotent");
        prop_assert_eq!(&once, &format!("{domain}\\{user}"));
        prop_assert_eq!(once, twice);

        let ipv6 = format!("fd00:{seg1:x}::{seg2:x}");
        let expected_addr = format!("[{ipv6}]:{port}");
        let session = rdp_session(&ipv6, port, &user, Some(domain));
        let content = build_rdp_file_content(&session).expect("rdp file");
        let expected_line = format!("full address:s:{expected_addr}");
        prop_assert!(content.contains(&expected_line));
        prop_assert_eq!(
            rdp_password_credential_target(&session).expect("cred target"),
            format!("TERMSRV/{expected_addr}")
        );
        // Pre-bracketed IPv6 does not double-bracket.
        let pre_bracketed = rdp_session(&format!("[{ipv6}]"), port, &user, None);
        prop_assert_eq!(
            rdp_password_credential_target(&pre_bracketed).expect("pre-bracketed target"),
            format!("TERMSRV/{expected_addr}")
        );
    }

    // PBT-4.1 & PBT-4.2: rename_payload UTF-8 byte lengths, numbered_conflict_candidate_name
    // uniqueness, and transfer_resume::binding length-prefixed injectivity
    #[test]
    fn pbt_4_1_and_4_2_rename_conflict_and_binding_invariants(
        source in "[/a-zA-Z0-9._\\-中🚀]{1,32}",
        target in "[/a-zA-Z0-9._\\-文🎉]{1,32}",
        stem in "[a-zA-Z0-9_-]{1,12}",
        ext in prop::option::of("[a-z0-9]{1,5}"),
        idx_a in 1usize..10_000usize,
        idx_b in 1usize..10_000usize,
        part_a in "[a-z0-9]{1,8}",
        part_b in "[a-z0-9]{1,8}",
        part_c in "[a-z0-9]{1,8}",
    ) {
        // rename_payload encodes UTF-8 byte lengths (not char counts).
        let payload = rename_payload(&source, &target);
        prop_assert_eq!(payload.len(), 8 + source.len() + target.len());
        let src_len = u32::from_be_bytes(payload[0..4].try_into().unwrap()) as usize;
        prop_assert_eq!(src_len, source.len());
        prop_assert_eq!(&payload[4..4 + src_len], source.as_bytes());
        let dst_off = 4 + src_len;
        let dst_len = u32::from_be_bytes(payload[dst_off..dst_off + 4].try_into().unwrap()) as usize;
        prop_assert_eq!(dst_len, target.len());
        prop_assert_eq!(&payload[dst_off + 4..], target.as_bytes());

        // numbered_conflict_candidate_name is injective in index, never equals original,
        // and preserves file extension when present.
        let name = match &ext {
            Some(e) => format!("{stem}.{e}"),
            None => stem.clone(),
        };
        let cand_a = numbered_conflict_candidate_name(&name, idx_a);
        let cand_b = numbered_conflict_candidate_name(&name, idx_b);
        prop_assert_ne!(&cand_a, &name);
        if idx_a != idx_b {
            prop_assert_ne!(&cand_a, &cand_b);
        }
        if let Some(e) = &ext {
            let expected_suffix = format!(".{e}");
            prop_assert!(cand_a.ends_with(&expected_suffix));
        }

        // Dotfile keeps suffix at the end rather than splitting at index 0.
        let dotfile = format!(".{stem}");
        let dot_cand = numbered_conflict_candidate_name(&dotfile, idx_a);
        prop_assert_eq!(dot_cand, format!("{dotfile} ({idx_a})"));

        // transfer_resume::binding is length-prefixed injective: ["ab","c"] != ["a","bc"].
        let ab = format!("{part_a}{part_b}");
        let bc = format!("{part_b}{part_c}");
        let b1 = binding(&[&ab, &part_c]);
        let b2 = binding(&[&part_a, &bc]);
        prop_assert_eq!(b1.len(), 64);
        prop_assert_ne!(b1, b2);
    }

    // PBT-5.3: ssh_container_service::parse_container_ps_output `|` vs `\t` parity & noise rejection
    #[test]
    fn pbt_5_3_container_ps_parity_and_noise_rejection(
        rows in prop::collection::vec(
            (
                "[0-9a-f]{12}",
                "[a-z][a-z0-9_-]{0,14}",
                "[a-z0-9._/-]{1,18}:[a-z0-9.-]{1,6}",
                prop_oneof![
                    Just("Up 5 minutes"),
                    Just("running"),
                    Just("Exited (0) 1 hour ago"),
                    Just("Created"),
                ],
            ),
            1..10,
        ),
        noise in prop::collection::vec(
            prop_oneof![
                Just(""),
                Just("   "),
                Just("WARNING: banner line without delimiters"),
                Just("only|two"),
                Just("one|two|three"),
                Just("||image|Up 1 minute"),
                Just("abc;rm -rf /|name|image|Up 1 minute"),
                Just("$(whoami)|name|image|Up 1 minute"),
            ],
            0..6,
        ),
    ) {
        let mut pipe_lines: Vec<String> = rows
            .iter()
            .map(|(id, name, image, status)| format!("{id}|{name}|{image}|{status}"))
            .collect();
        let tab_lines: Vec<String> = rows
            .iter()
            .map(|(id, name, image, status)| format!("{id}\t{name}\t{image}\t{status}"))
            .collect();
        for n in &noise {
            pipe_lines.push((*n).to_string());
        }

        let from_pipe_noisy = parse_container_ps_output(&pipe_lines.join("\n"));
        let from_tab_clean = parse_container_ps_output(&tab_lines.join("\n"));
        prop_assert_eq!(&from_pipe_noisy, &from_tab_clean);
        prop_assert_eq!(from_pipe_noisy.len(), rows.len());

        let mut seen_stopped = false;
        for entry in &from_pipe_noisy {
            if !entry.running {
                seen_stopped = true;
            } else {
                prop_assert!(!seen_stopped);
            }
        }
    }

    // PBT-8.1: desktop_compatibility::browser_args_for_webview2_version >= 152 gate,
    // Wry default preservation, idempotence & non-duplication
    #[cfg(windows)]
    #[test]
    fn pbt_8_1_webview2_compatibility_gate_defaults_and_idempotence(
        low_major in 0u32..152u32,
        high_major in 152u32..400u32,
        build in 0u32..9999u32,
        feat in "[A-Za-z][A-Za-z0-9]{1,14}",
        extra in "--[a-z]{3,10}=[a-z0-9]{1,10}",
    ) {
        use zterm_lib::desktop_compatibility::browser_args_for_webview2_version;

        let low = format!("{low_major}.0.{build}.1");
        prop_assert!(browser_args_for_webview2_version(&low, None).is_none());
        prop_assert!(browser_args_for_webview2_version(&low, Some(&extra)).is_none());

        let high = format!("{high_major}.0.{build}.1");
        let defaults = browser_args_for_webview2_version(&high, None).expect("high major");
        prop_assert!(defaults.contains("msWebOOUI"));
        prop_assert!(defaults.contains("msPdfOOUI"));
        prop_assert!(defaults.contains("msSmartScreenProtection"));
        prop_assert!(defaults.contains("--autoplay-policy=no-user-gesture-required"));
        prop_assert_eq!(defaults.matches("HideCursorWhileTyping").count(), 1);
        prop_assert_eq!(
            browser_args_for_webview2_version(&high, Some(&defaults)).expect("idempotent"),
            defaults
        );

        let custom = format!("--disable-features={feat} {extra}");
        let merged = browser_args_for_webview2_version(&high, Some(&custom)).expect("merged");
        prop_assert!(merged.contains(&feat));
        prop_assert!(merged.contains(&extra));
        prop_assert_eq!(merged.matches("HideCursorWhileTyping").count(), 1);
        prop_assert_eq!(
            browser_args_for_webview2_version(&high, Some(&merged)).expect("idempotent custom"),
            merged
        );
    }
}
