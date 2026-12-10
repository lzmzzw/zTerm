// Author: Liz
// Comprehensive property-based regression suite covering historical bug families:
// PBT-1.1, PBT-3.1, PBT-3.2, PBT-3.4, PBT-4.1, PBT-4.2, PBT-5.2, PBT-5.3, PBT-8.1.
use std::sync::Arc;

use base64::{engine::general_purpose::STANDARD as BASE64_STANDARD, Engine as _};
use proptest::prelude::*;
use russh::keys::{self, PublicKey};
use russh_sftp::protocol::FileAttributes;
use zterm_lib::{
    models::{
        history::{HistoryScopeKind, HistorySearchOptions},
        session::{effective_rdp_username, AuthMode, RdpOptions, SavedSession, SessionType},
    },
    services::{
        command_history_service::CommandHistoryService,
        rdp_service::{
            build_mstsc_arguments, build_rdp_file_content, rdp_password_credential_target,
        },
        sftp_service::transfer_publish::{rename_payload, validate_remote_source},
        ssh_container_service::{build_container_list_script, parse_container_ps_output},
        ssh_host_key::{recorded_host_keys, validate_host_patterns},
        ssh_openssh_config::config_arguments,
        terminal_utf8::TerminalUtf8Decoder,
        transfer_resume::{binding, valid_manifest},
    },
    storage::{
        history::search_command_history,
        sqlite::SqliteStore,
        transfer_resume::TransferResumeManifest,
    },
};

fn test_ed25519_key(seed: u8) -> PublicKey {
    keys::PrivateKey::new(
        keys::ssh_key::private::Ed25519Keypair::from_seed(&[seed; 32]).into(),
        "proptest",
    )
    .expect("test key should generate")
    .public_key()
    .clone()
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
        cases: 96,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    // PBT-1.1: TerminalUtf8Decoder arbitrary bytes x arbitrary cuts == String::from_utf8_lossy + pending.len() <= 3
    #[test]
    fn pbt_1_1_terminal_utf8_decoder_matches_lossy_across_arbitrary_cuts(
        bytes in prop::collection::vec(any::<u8>(), 0..256),
        mut cuts in prop::collection::vec(0usize..256, 0..32),
    ) {
        cuts.sort_unstable();
        cuts.dedup();
        let mut decoder = TerminalUtf8Decoder::default();
        let mut decoded = String::new();
        let mut start = 0usize;
        for cut in cuts {
            let end = cut.min(bytes.len());
            if end >= start {
                decoded.push_str(&decoder.decode(&bytes[start..end]));
                prop_assert!(
                    decoder.pending_len() <= 3,
                    "pending bytes must never exceed 3, got {}",
                    decoder.pending_len()
                );
                start = end;
            }
        }
        decoded.push_str(&decoder.decode(&bytes[start..]));
        prop_assert!(decoder.pending_len() <= 3);
        decoded.push_str(&decoder.finish());
        prop_assert_eq!(decoder.pending_len(), 0);
        prop_assert_eq!(decoder.finish(), "");
        let expected = String::from_utf8_lossy(&bytes);
        prop_assert_eq!(decoded.as_str(), expected.as_ref());
    }

    // PBT-3.1: ssh_host_key fail-closed markers, malformed hashed hosts, and negation dominance
    #[test]
    fn pbt_3_1_ssh_host_key_markers_fail_closed_and_negation_dominates(
        label in "[a-z][a-z0-9-]{0,12}",
        tld in "[a-z]{2,6}",
        marker in prop_oneof![
            Just("@revoked"),
            Just("@cert-authority"),
            Just("@custom-marker"),
        ],
        bad_hash in prop_oneof![
            Just("|2|YQ==|AAAAAAAAAAAAAAAAAAAAAAAAAAA="),
            Just("|1|not!base64|AAAAAAAAAAAAAAAAAAAAAAAAAAA="),
            Just("|1|YQ==|short"),
            Just("!|1|YQ==|AAAAAAAAAAAAAAAAAAAAAAAAAAA="),
            Just("example.test,,other.test"),
            Just("example.test,"),
            Just(",example.test"),
        ],
    ) {
        let host = format!("{label}.{tld}");
        let other = format!("other-{label}.{tld}");
        let public = test_ed25519_key(42).to_openssh().expect("openssh key");

        // Any @marker line must fail closed.
        let marked = format!("{marker} {host} {public}\n");
        prop_assert!(recorded_host_keys(&marked, &host, 22).is_err());

        // Malformed host patterns must fail closed.
        prop_assert!(validate_host_patterns(bad_hash).is_err());
        let bad_entry = format!("{bad_hash} {public}\n");
        prop_assert!(recorded_host_keys(&bad_entry, &host, 22).is_err());

        // Negation dominance regardless of pattern order.
        let neg_first = format!("!{host},*.{tld} {public}\n");
        let neg_last = format!("*.{tld},!{host} {public}\n");
        prop_assert!(recorded_host_keys(&neg_first, &host, 22).expect("valid").is_empty());
        prop_assert!(recorded_host_keys(&neg_last, &host, 22).expect("valid").is_empty());
        prop_assert_eq!(recorded_host_keys(&neg_first, &other, 22).expect("valid").len(), 1);
        prop_assert_eq!(recorded_host_keys(&neg_last, &other, 22).expect("valid").len(), 1);
    }

    // PBT-3.2: ssh_openssh_config::config_arguments zero flag injection & port bounds
    #[test]
    fn pbt_3_2_openssh_config_arguments_prevent_flag_injection_and_enforce_port_bounds(
        user in "[a-zA-Z0-9._-]{1,12}",
        host in "[a-zA-Z0-9][a-zA-Z0-9.-]{0,20}",
        port in 1u16..=65535u16,
        bad_flag in "-[a-zA-Z0-9=_-]{1,16}",
        overflow_port in 65536u32..100000u32,
    ) {
        // Flag-like hosts must be rejected directly and with user prefix.
        let user_bad_flag = format!("{user}@{bad_flag}");
        prop_assert!(config_arguments(&bad_flag).is_err());
        prop_assert!(config_arguments(&user_bad_flag).is_err());

        // Out-of-range ports must be rejected.
        let zero_port = format!("{host}:0");
        let high_port = format!("{host}:{overflow_port}");
        prop_assert!(config_arguments(&zero_port).is_err());
        prop_assert!(config_arguments(&high_port).is_err());

        // Valid host/user/port always separates host after `--` and never injects extra flags.
        let target = format!("{user}@{host}:{port}");
        let args = config_arguments(&target).expect("valid target should parse");
        prop_assert_eq!(args[0].as_str(), "-G");
        let dash_dash_idx = args
            .iter()
            .rposition(|arg| arg == "--")
            .expect("must include --");
        prop_assert_eq!(dash_dash_idx + 2, args.len());
        prop_assert_eq!(args[dash_dash_idx + 1].as_str(), host.as_str());
        prop_assert!(!args[dash_dash_idx + 1].starts_with('-'));
        prop_assert!(args.windows(2).any(|w| w[0] == "-l" && w[1] == user));
        prop_assert!(args.windows(2).any(|w| w[0] == "-p" && w[1] == port.to_string()));
    }

    // PBT-3.4: effective_rdp_username domain idempotence & IPv6 bracketing
    #[test]
    fn pbt_3_4_rdp_username_domain_idempotence_and_ipv6_bracketing(
        domain in "[A-Z][A-Z0-9]{1,8}",
        user in "[a-z][a-z0-9._-]{1,12}",
        seg1 in 0u16..=0xffffu16,
        seg2 in 0u16..=0xffffu16,
        port in 1u16..=65535u16,
    ) {
        let options = RdpOptions {
            domain: Some(domain.clone()),
            width: 1440,
            height: 900,
            color_depth: 24,
            redirect_clipboard: true,
            fullscreen: false,
        };
        let once = effective_rdp_username(&user, Some(&options)).expect("non-empty username");
        prop_assert_eq!(&once, &format!("{domain}\\{user}"));
        let twice = effective_rdp_username(&once, Some(&options)).expect("idempotent username");
        prop_assert_eq!(once, twice);

        // UPN usernames (user@domain) must not be prefixed with domain\.
        let upn = format!("{user}@corp.example");
        let upn_effective = effective_rdp_username(&upn, Some(&options));
        prop_assert_eq!(upn_effective.as_deref(), Some(upn.as_str()));

        // IPv6 addresses must be bracketed once in both credential target and .rdp file.
        let ipv6 = format!("2001:db8:{seg1:x}::{seg2:x}");
        let session = rdp_session(&ipv6, port, &user, Some(domain.clone()));
        let expected_addr = format!("[{ipv6}]:{port}");
        prop_assert_eq!(
            rdp_password_credential_target(&session).expect("target"),
            format!("TERMSRV/{expected_addr}")
        );
        let content = build_rdp_file_content(&session).expect("rdp content");
        let expected_full_addr_line = format!("full address:s:{expected_addr}");
        let expected_username_line = format!("username:s:{domain}\\{user}");
        prop_assert!(content.contains(&expected_full_addr_line));
        prop_assert!(content.contains(&expected_username_line));

        // Already bracketed IPv6 must not double-bracket.
        let bracketed_session = rdp_session(&format!("[{ipv6}]"), port, &user, None);
        prop_assert_eq!(
            rdp_password_credential_target(&bracketed_session).expect("bracketed target"),
            format!("TERMSRV/{expected_addr}")
        );
        let mstsc = build_mstsc_arguments(&session).expect("mstsc args");
        prop_assert_eq!(mstsc.program, "mstsc.exe");
    }

    // PBT-4.1 & PBT-4.2: rename_payload UTF-8 byte lengths, validate_remote_source drift,
    // transfer_resume::binding injectivity, and valid_manifest bounds
    #[test]
    fn pbt_4_1_and_4_2_transfer_publish_and_resume_invariants(
        source_path in "[/a-zA-Z0-9._\\-中🚀]{1,40}",
        target_path in "[/a-zA-Z0-9._\\-文🎉]{1,40}",
        size in 0u64..10_000_000u64,
        mtime in any::<Option<u32>>(),
        delta_size in 1u64..1024u64,
        part_a in "[a-z0-9]{1,8}",
        part_b in "[a-z0-9]{1,8}",
        part_c in "[a-z0-9]{1,8}",
        confirmed_offset in 0u64..10_000_000u64,
    ) {
        // PBT-4.1: rename_payload encodes exact UTF-8 byte lengths (not char counts).
        let payload = rename_payload(&source_path, &target_path);
        prop_assert_eq!(payload.len(), 8 + source_path.len() + target_path.len());
        let src_len = u32::from_be_bytes(payload[0..4].try_into().unwrap()) as usize;
        prop_assert_eq!(src_len, source_path.len());
        prop_assert_eq!(&payload[4..4 + src_len], source_path.as_bytes());
        let dst_off = 4 + src_len;
        let dst_len = u32::from_be_bytes(payload[dst_off..dst_off + 4].try_into().unwrap()) as usize;
        prop_assert_eq!(dst_len, target_path.len());
        prop_assert_eq!(&payload[dst_off + 4..], target_path.as_bytes());

        // PBT-4.1: validate_remote_source rejects any size/mtime/copied drift.
        let before = FileAttributes {
            size: Some(size),
            mtime,
            ..FileAttributes::empty()
        };
        prop_assert!(validate_remote_source(&before, &before, size).is_ok());
        let drifted_size = FileAttributes {
            size: Some(size.saturating_add(delta_size)),
            mtime,
            ..FileAttributes::empty()
        };
        prop_assert!(validate_remote_source(&before, &drifted_size, size).is_err());
        let drifted_mtime = FileAttributes {
            size: Some(size),
            mtime: Some(mtime.unwrap_or(0).wrapping_add(1)),
            ..FileAttributes::empty()
        };
        prop_assert!(validate_remote_source(&before, &drifted_mtime, size).is_err());
        prop_assert!(validate_remote_source(&before, &before, size.saturating_add(delta_size)).is_err());

        // PBT-4.2: length-prefixed binding is injective across boundary shifts.
        let ab = format!("{part_a}{part_b}");
        let bc = format!("{part_b}{part_c}");
        let b1 = binding(&[&ab, &part_c]);
        let b2 = binding(&[&part_a, &bc]);
        prop_assert_eq!(b1.len(), 64);
        prop_assert_ne!(&b1, &b2);

        // PBT-4.2: valid_manifest enforces version, binding, total_bytes, source_sha256,
        // offset <= total_bytes, and 64-char hex prefix_sha256.
        let valid_hex = "0123456789abcdef".repeat(4);
        let bounded_offset = confirmed_offset % (size.saturating_add(1));
        let manifest = TransferResumeManifest {
            version: 1,
            binding: b1.clone(),
            partial_path: "/tmp/.zterm-00000000-0000-0000-0000-000000000000.partial".into(),
            total_bytes: size,
            source_sha256: valid_hex.clone(),
            confirmed_offset: bounded_offset,
            prefix_sha256: valid_hex.clone(),
        };
        prop_assert!(valid_manifest(&manifest, &b1, size, &valid_hex));

        let mut bad_offset = manifest.clone();
        bad_offset.confirmed_offset = size.saturating_add(1);
        prop_assert!(!valid_manifest(&bad_offset, &b1, size, &valid_hex));

        let mut bad_version = manifest.clone();
        bad_version.version = 2;
        prop_assert!(!valid_manifest(&bad_version, &b1, size, &valid_hex));

        let mut bad_hex = manifest.clone();
        bad_hex.prefix_sha256 = "g".repeat(64);
        prop_assert!(!valid_manifest(&bad_hex, &b1, size, &valid_hex));
    }

    // PBT-5.2: command_history_service OSC 633 byte-level split invariance
    #[test]
    fn pbt_5_2_osc_633_byte_level_split_invariance(
        prefix in "[a-zA-Z0-9 _\\-中🚀]{0,20}",
        cmd1 in "[a-zA-Z0-9._/\\- ]{1,24}",
        middle in "[a-zA-Z0-9 _\\-文]{0,20}",
        cmd2 in "[a-zA-Z0-9._/\\- ]{1,24}",
        suffix in "[a-zA-Z0-9 _\\-🎉]{0,20}",
        mut cuts in prop::collection::vec(0usize..256, 1..20),
    ) {
        prop_assume!(!cmd1.trim().is_empty() && !cmd2.trim().is_empty());
        let marker1 = format!("\x1b]633;ZTermCommand;{}\x07", BASE64_STANDARD.encode(cmd1.as_bytes()));
        let marker2 = format!("\x1b]633;ZTermCommand;{}\x07", BASE64_STANDARD.encode(cmd2.as_bytes()));
        let stream = format!("{prefix}{marker1}{middle}{marker2}{suffix}");
        let bytes = stream.as_bytes();

        // Whole-stream reference
        let whole_store = Arc::new(SqliteStore::open_in_memory().expect("store"));
        let whole_service = CommandHistoryService::new(Arc::clone(&whole_store));
        whole_service.register_runtime(
            "rt",
            None,
            Some(HistoryScopeKind::LocalProfile),
            Some("pwsh".into()),
        );
        whole_service.enable_shell_integration("rt");
        let (whole_visible, whole_changed) = whole_service
            .consume_output_bytes("rt", bytes)
            .expect("whole consume");

        // Arbitrarily byte-split stream
        cuts.sort_unstable();
        cuts.dedup();
        let split_store = Arc::new(SqliteStore::open_in_memory().expect("store"));
        let split_service = CommandHistoryService::new(Arc::clone(&split_store));
        split_service.register_runtime(
            "rt",
            None,
            Some(HistoryScopeKind::LocalProfile),
            Some("pwsh".into()),
        );
        split_service.enable_shell_integration("rt");
        let mut split_visible = Vec::new();
        let mut split_changed = false;
        let mut start = 0usize;
        for cut in cuts {
            let end = cut.min(bytes.len());
            if end >= start {
                let (chunk, changed) = split_service
                    .consume_output_bytes("rt", &bytes[start..end])
                    .expect("chunk consume");
                split_visible.extend_from_slice(&chunk);
                split_changed |= changed;
                start = end;
            }
        }
        let (tail, changed) = split_service
            .consume_output_bytes("rt", &bytes[start..])
            .expect("tail consume");
        split_visible.extend_from_slice(&tail);
        split_changed |= changed;

        prop_assert_eq!(&split_visible, &whole_visible);
        prop_assert_eq!(split_changed, whole_changed);
        prop_assert_eq!(
            String::from_utf8(split_visible).expect("valid utf8"),
            format!("{prefix}{middle}{suffix}")
        );

        let whole_entries = search_command_history(
            whole_store.as_ref(),
            HistorySearchOptions {
                query: None,
                scope_kind: Some(HistoryScopeKind::LocalProfile),
                scope_id: Some("pwsh".into()),
                limit: Some(10),
                deduplicate: None,
            },
        )
        .expect("whole history");
        let split_entries = search_command_history(
            split_store.as_ref(),
            HistorySearchOptions {
                query: None,
                scope_kind: Some(HistoryScopeKind::LocalProfile),
                scope_id: Some("pwsh".into()),
                limit: Some(10),
                deduplicate: None,
            },
        )
        .expect("split history");
        let mut whole_cmds: Vec<_> = whole_entries.iter().map(|e| e.command.as_str()).collect();
        let mut split_cmds: Vec<_> = split_entries.iter().map(|e| e.command.as_str()).collect();
        whole_cmds.sort_unstable();
        split_cmds.sort_unstable();
        prop_assert_eq!(split_cmds, whole_cmds);
        prop_assert_eq!(whole_entries.len(), 2);
    }

    // PBT-5.3: ssh_container_service::parse_container_ps_output `|` and `\t` round-trip parity
    #[test]
    fn pbt_5_3_container_ps_pipe_and_tab_round_trip_parity(
        rows in prop::collection::vec(
            (
                "[0-9a-f]{12}",
                "[a-z][a-z0-9_-]{0,14}",
                "[a-z0-9._/-]{1,20}:[a-z0-9.-]{1,8}",
                prop_oneof![
                    Just("Up 3 minutes"),
                    Just("running"),
                    Just("Exited (0) 2 hours ago"),
                    Just("Created"),
                ],
            ),
            1..12,
        )
    ) {
        let pipe_stdout = rows
            .iter()
            .map(|(id, name, image, status)| format!("{id}|{name}|{image}|{status}"))
            .collect::<Vec<_>>()
            .join("\n");
        let tab_stdout = rows
            .iter()
            .map(|(id, name, image, status)| format!("{id}\t{name}\t{image}\t{status}"))
            .collect::<Vec<_>>()
            .join("\n");

        let from_pipe = parse_container_ps_output(&pipe_stdout);
        let from_tab = parse_container_ps_output(&tab_stdout);
        prop_assert_eq!(&from_pipe, &from_tab);
        prop_assert_eq!(from_pipe.len(), rows.len());

        // Running containers must always sort before stopped containers.
        let mut seen_stopped = false;
        for item in &from_pipe {
            if !item.running {
                seen_stopped = true;
            } else {
                prop_assert!(!seen_stopped, "running container appeared after stopped one");
            }
        }
        let script = build_container_list_script("docker").expect("script");
        prop_assert!(script.contains("{{.ID}}|{{.Names}}|{{.Image}}|{{.Status}}"));
    }

    // PBT-8.1: desktop_compatibility::browser_args_for_webview2_version >= 152 merge idempotence
    // & default Wry flags preservation
    #[cfg(windows)]
    #[test]
    fn pbt_8_1_webview2_browser_args_threshold_idempotence_and_wry_defaults(
        low_major in 0u32..152u32,
        high_major in 152u32..500u32,
        minor in 0u32..9999u32,
        existing_feature in "[A-Za-z][A-Za-z0-9]{1,16}",
        extra_flag in "--[a-z]{2,10}=[a-z0-9:/.]{1,16}",
    ) {
        use zterm_lib::desktop_compatibility::browser_args_for_webview2_version;

        let low_ver = format!("{low_major}.0.{minor}.1");
        prop_assert!(browser_args_for_webview2_version(&low_ver, None).is_none());
        prop_assert!(browser_args_for_webview2_version(&low_ver, Some(&extra_flag)).is_none());

        let high_ver = format!("{high_major}.0.{minor}.1");

        // When existing_args is None, default Wry flags must be preserved alongside HideCursorWhileTyping.
        let default_args = browser_args_for_webview2_version(&high_ver, None)
            .expect("major >= 152 must produce args");
        prop_assert!(default_args.contains("msWebOOUI"));
        prop_assert!(default_args.contains("msPdfOOUI"));
        prop_assert!(default_args.contains("msSmartScreenProtection"));
        prop_assert!(default_args.contains("--autoplay-policy=no-user-gesture-required"));
        prop_assert!(default_args.contains("HideCursorWhileTyping"));

        // Merge idempotence on default args and custom args.
        let merged_default_again =
            browser_args_for_webview2_version(&high_ver, Some(&default_args)).expect("idempotent");
        prop_assert_eq!(merged_default_again, default_args);

        let custom = format!("--disable-features={existing_feature} {extra_flag}");
        let once = browser_args_for_webview2_version(&high_ver, Some(&custom)).expect("merged");
        prop_assert!(once.contains(&existing_feature));
        prop_assert!(once.contains(&extra_flag));
        prop_assert!(once.contains("HideCursorWhileTyping"));
        let twice = browser_args_for_webview2_version(&high_ver, Some(&once)).expect("idempotent");
        prop_assert_eq!(twice, once);

        let no_disable_flag = extra_flag.clone();
        let appended_once =
            browser_args_for_webview2_version(&high_ver, Some(&no_disable_flag)).expect("appended");
        prop_assert!(appended_once.contains(&no_disable_flag));
        prop_assert!(appended_once.contains("--disable-features=HideCursorWhileTyping"));
        let appended_twice =
            browser_args_for_webview2_version(&high_ver, Some(&appended_once)).expect("idempotent");
        prop_assert_eq!(appended_twice, appended_once);
    }
}
