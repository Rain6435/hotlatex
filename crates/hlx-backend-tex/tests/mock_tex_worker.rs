#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Deterministic mock checkpointed TeX snapshot worker and Unix end-to-end test suite.
//!
//! Because this target uses `harness = false`, invoking the binary with `--hlx-mock-worker` runs a
//! strictly single-threaded mock worker with real POSIX `fork()` checkpoints and genuine XDV v7 +
//! SyncTeX + `.log` output. It speaks both the native protocol and the wire format of real
//! TeXpresso workers. Running the test binary normally executes all Section 5.1 tests against
//! itself, once per protocol.

#[cfg(unix)]
mod unix_suite {
    use std::collections::BTreeMap;
    use std::io::{Read, Write};
    use std::os::unix::io::AsRawFd;
    use std::os::unix::net::UnixStream;
    use std::time::Duration;

    use hlx_backend::{CancelToken, CompilerBackend, DiagnosticCode, Severity};
    use hlx_backend_tex::protocol::{
        ClientMessage, HandshakeMode, OpenMode, ServerMessage, client_handshake,
        read_server_message, write_client_message,
    };
    use hlx_backend_tex::unix_ipc::{
        ForkOutcome, adopt_unix_stream_from_fd, exit_child_immediately, fork_process,
        install_sigchld_reaper, is_process_alive, is_zombie_process, send_bytes_with_fd,
        send_chld_unix, set_pdeathsig_sigterm, try_reap_child, unix_socket_pair,
    };
    use hlx_backend_tex::{CheckpointedTexBackend, TexBridgeConfig, XdvBuilder, pt_to_sp};
    use hlx_scene::{PageScene, SceneKind};
    use hlx_vfs::Vfs;

    type TestFn = fn(HandshakeMode);

    const FD_SRC: u32 = 1;
    const FD_XDV: u32 = 2;
    const FD_SYNCTEX: u32 = 3;
    const FD_LOG: u32 = 4;

    pub(crate) fn run_main() {
        let args: Vec<String> = std::env::args().collect();
        if args.iter().any(|a| a == "--hlx-mock-worker") {
            if let Err(err) = run_mock_worker() {
                eprintln!("mock worker error: {err}");
                std::process::exit(2);
            }
            return;
        }

        let tests: &[(&str, TestFn)] = &[
            (
                "twenty_page_compile_and_page_15_rollback",
                test_twenty_page_compile_and_page_15_rollback,
            ),
            (
                "preamble_edit_invalidates_all_and_restarts",
                test_preamble_edit_invalidates_all_and_restarts,
            ),
            (
                "drop_cleans_all_child_processes_zero_zombies",
                test_drop_cleans_all_child_processes_zero_zombies,
            ),
            (
                "error_recovery_preserves_valid_snapshots",
                test_error_recovery_preserves_valid_snapshots,
            ),
            (
                "spic_gpic_cache_and_content_hash_invalidation",
                test_spic_gpic_cache_and_content_hash_invalidation,
            ),
            (
                "compile_viewport_early_stop_and_converge",
                test_compile_viewport_early_stop_and_converge,
            ),
        ];

        println!("running {} tests (mock_tex_worker)", 2 * tests.len());
        for (name, func) in tests {
            for mode in [HandshakeMode::HlxTex, HandshakeMode::TeXpresso] {
                print!("test {name} ({mode:?}) ... ");
                let _ = std::io::stdout().flush();
                func(mode);
                println!("ok");
            }
        }
        println!(
            "\ntest result: ok. {} passed; 0 failed; 0 ignored; 0 measured; 0 filtered out",
            2 * tests.len()
        );
    }

    /// Worker end of the socket, speaking either wire format.
    struct MockSocket {
        stream: UnixStream,
        mode: HandshakeMode,
        /// Next `READ` offset of each file, which TeXpresso workers send along.
        read_pos: BTreeMap<u32, u32>,
    }

    impl MockSocket {
        fn send(&mut self, msg: &ClientMessage) -> Result<(), Box<dyn std::error::Error>> {
            if self.mode == HandshakeMode::HlxTex {
                write_client_message(&mut self.stream, msg)?;
                return Ok(());
            }
            // Written out by hand, so that the test does not share code with the coordinator.
            let mut frame = Vec::new();
            let mut start = |tag: &[u8; 4]| {
                frame.extend_from_slice(tag);
                frame.extend_from_slice(&1234u32.to_le_bytes());
            };
            match msg {
                ClientMessage::Open {
                    file_id,
                    mode,
                    path,
                } => {
                    start(match mode {
                        OpenMode::Read => b"OPRD",
                        _ => b"OPWR",
                    });
                    frame.extend_from_slice(&file_id.to_le_bytes());
                    frame.extend_from_slice(path.as_bytes());
                    frame.extend_from_slice(b"\0OTHR");
                    self.read_pos.insert(*file_id, 0);
                }
                ClientMessage::Read { file_id, max_len } => {
                    start(b"READ");
                    let pos = self.read_pos.get(file_id).copied().unwrap_or(0);
                    for value in [*file_id, pos, *max_len] {
                        frame.extend_from_slice(&value.to_le_bytes());
                    }
                }
                ClientMessage::Seen { file_id, byte_pos } => {
                    start(b"SEEN");
                    frame.extend_from_slice(&file_id.to_le_bytes());
                    frame.extend_from_slice(&(*byte_pos as u32).to_le_bytes());
                }
                ClientMessage::Write { file_id, data } => {
                    start(b"APND");
                    frame.extend_from_slice(&file_id.to_le_bytes());
                    frame.extend_from_slice(&(data.len() as u32).to_le_bytes());
                    frame.extend_from_slice(data);
                }
                ClientMessage::Close { file_id } => {
                    start(b"CLOS");
                    frame.extend_from_slice(&file_id.to_le_bytes());
                }
                ClientMessage::GetPic { path, kind, page } => {
                    start(b"GPIC");
                    frame.extend_from_slice(path.as_bytes());
                    frame.push(0);
                    frame.extend_from_slice(&u32::from(*kind).to_le_bytes());
                    frame.extend_from_slice(&page.to_le_bytes());
                }
                ClientMessage::StorePic {
                    path,
                    kind,
                    page,
                    bounds,
                } => {
                    start(b"SPIC");
                    frame.extend_from_slice(path.as_bytes());
                    frame.push(0);
                    frame.extend_from_slice(&u32::from(*kind).to_le_bytes());
                    frame.extend_from_slice(&page.to_le_bytes());
                    for bound in bounds {
                        frame.extend_from_slice(&(*bound as f32).to_le_bytes());
                    }
                }
                // A TeXpresso worker just exits.
                ClientMessage::Done { .. } => return Ok(()),
                other => return Err(format!("TeXpresso has no {other:?}").into()),
            }
            self.stream.write_all(&frame)?;
            Ok(())
        }

        fn recv(&mut self) -> Result<ServerMessage, Box<dyn std::error::Error>> {
            if self.mode == HandshakeMode::HlxTex {
                return Ok(read_server_message(&mut self.stream)?);
            }
            let mut tag = [0u8; 4];
            self.stream.read_exact(&mut tag)?;
            Ok(match &tag {
                b"DONE" => ServerMessage::Done,
                b"PASS" => ServerMessage::Pass,
                b"FORK" => ServerMessage::Fork,
                b"OPEN" => {
                    self.recv_bytes()?;
                    ServerMessage::Done
                }
                b"READ" => ServerMessage::Read {
                    data: self.recv_bytes()?,
                },
                b"GPIC" => {
                    let mut raw = [0u8; 16];
                    self.stream.read_exact(&mut raw)?;
                    ServerMessage::PicBounds([0.0; 4])
                }
                other => return Err(format!("unexpected tag {other:?}").into()),
            })
        }

        fn recv_bytes(&mut self) -> std::io::Result<Vec<u8>> {
            let mut len = [0u8; 4];
            self.stream.read_exact(&mut len)?;
            let mut data = vec![0u8; u32::from_le_bytes(len) as usize];
            self.stream.read_exact(&mut data)?;
            Ok(data)
        }
    }

    /// Forks like TeXpresso's `texpresso_fork_with_channel`: the parent sleeps until the child
    /// exits and then expects the answer to `CHLD` on its own socket.
    fn texpresso_fork(
        sock: &mut MockSocket,
        parent_end: UnixStream,
        child_end: UnixStream,
    ) -> Result<(), Box<dyn std::error::Error>> {
        match fork_process()? {
            ForkOutcome::Parent(child_pid) => {
                let mut frame = b"CHLD\0\0\0\0".to_vec();
                frame.extend_from_slice(&child_pid.to_le_bytes());
                send_bytes_with_fd(&sock.stream, &frame, parent_end.as_raw_fd())?;
                drop(parent_end);
                drop(child_end);
                while !try_reap_child(child_pid)? {
                    std::thread::sleep(Duration::from_millis(1));
                }
                match sock.recv() {
                    Ok(ServerMessage::Done) => Ok(()),
                    _ => exit_child_immediately(0),
                }
            }
            ForkOutcome::Child => {
                sock.stream = child_end;
                Ok(())
            }
        }
    }

    fn run_mock_worker() -> Result<(), Box<dyn std::error::Error>> {
        set_pdeathsig_sigterm()?;
        let (mode, raw_fd) = match std::env::var("TEXPRESSO_FD") {
            Ok(fd) => (HandshakeMode::TeXpresso, fd),
            Err(_) => (HandshakeMode::HlxTex, std::env::var("HLX_TEX_IPC_FD")?),
        };
        if mode == HandshakeMode::HlxTex {
            // A TeXpresso worker waits for each child itself.
            install_sigchld_reaper()?;
        }
        let mut stream = adopt_unix_stream_from_fd(raw_fd.parse()?)?;
        client_handshake(&mut stream, mode)?;
        let mut sock = MockSocket {
            stream,
            mode,
            read_pos: BTreeMap::new(),
        };

        // Open root source and virtual output streams.
        let root_path = "main.tex";
        sock.send(&ClientMessage::Open {
            file_id: FD_SRC,
            mode: OpenMode::Read,
            path: root_path.to_owned(),
        })?;
        match sock.recv()? {
            ServerMessage::Done => {}
            other => return Err(format!("expected DONE for OPEN src, got {other:?}").into()),
        }

        for (fd, path) in [
            (FD_XDV, "main.xdv"),
            (FD_SYNCTEX, "main.synctex"),
            (FD_LOG, "main.log"),
        ] {
            sock.send(&ClientMessage::Open {
                file_id: fd,
                mode: OpenMode::Write,
                path: path.to_owned(),
            })?;
            match sock.recv()? {
                ServerMessage::Done => {}
                other => return Err(format!("expected DONE for OPEN {path}, got {other:?}").into()),
            }
        }

        // Emit initial XDV preamble and SyncTeX header.
        let mut xdv_pre = XdvBuilder::new();
        xdv_pre.preamble(7, "hlx mock worker");
        xdv_pre.define_native_font_v7(1, pt_to_sp(12.0), "MockRoman", 0, None);
        send_write(&mut sock, FD_XDV, &xdv_pre.into_bytes())?;

        let synctex_hdr = "\
SyncTeX Version:1
Input:1:main.tex
Output:xdv
Magnification:1000
Unit:1
X Offset:0
Y Offset:0
Content:
";
        send_write(&mut sock, FD_SYNCTEX, synctex_hdr.as_bytes())?;

        // Track exact consumed offset and input read-ahead buffer (cleared on FLSH).
        let mut input_buf: Vec<u8> = Vec::new();
        let mut seen_pos: u64 = 0;
        let mut line_num: u32 = 0;
        let mut page_num: u32 = 0;
        let mut in_body = false;

        loop {
            // Pull another chunk whenever we don't yet have a complete line.
            while !input_buf.contains(&b'\n') {
                let Some(chunk) = read_with_fork_and_flush(&mut sock, FD_SRC, 16)? else {
                    // EOF reached cleanly.
                    if !input_buf.is_empty() {
                        break;
                    }
                    let mut xdv_post = XdvBuilder::new();
                    xdv_post.post();
                    send_write(&mut sock, FD_XDV, &xdv_post.into_bytes())?;
                    for fd in [FD_SRC, FD_XDV, FD_SYNCTEX, FD_LOG] {
                        sock.send(&ClientMessage::Close { file_id: fd })?;
                        let _ = sock.recv()?;
                    }
                    sock.send(&ClientMessage::Done { exit_code: 0 })?;
                    return Ok(());
                };
                if chunk.is_empty() {
                    break;
                }
                if chunk == b"\x00FLUSH\x00" {
                    input_buf.clear();
                    sock.read_pos.insert(FD_SRC, seen_pos as u32);
                    continue;
                }
                input_buf.extend_from_slice(&chunk);
            }

            if input_buf.is_empty() {
                let mut xdv_post = XdvBuilder::new();
                xdv_post.post();
                send_write(&mut sock, FD_XDV, &xdv_post.into_bytes())?;
                for fd in [FD_SRC, FD_XDV, FD_SYNCTEX, FD_LOG] {
                    sock.send(&ClientMessage::Close { file_id: fd })?;
                    let _ = sock.recv()?;
                }
                sock.send(&ClientMessage::Done { exit_code: 0 })?;
                return Ok(());
            }

            // Consume one exact line from `input_buf`.
            let split_idx = input_buf
                .iter()
                .position(|&b| b == b'\n')
                .map_or(input_buf.len(), |idx| idx + 1);
            let raw_line: Vec<u8> = input_buf.drain(0..split_idx).collect();
            seen_pos = seen_pos.saturating_add(raw_line.len() as u64);
            line_num = line_num.saturating_add(1);

            sock.send(&ClientMessage::Seen {
                file_id: FD_SRC,
                byte_pos: seen_pos,
            })?;

            let line = String::from_utf8_lossy(&raw_line);
            let trimmed = line.trim();

            if trimmed == "\\begin{document}" {
                in_body = true;
                continue;
            }
            if !in_body || trimmed == "\\end{document}" || trimmed.is_empty() {
                continue;
            }

            if trimmed.contains("\\undefinedcmd") {
                let log_msg = format!(
                    "(./main.tex\n! Undefined control sequence.\nl.{line_num} {trimmed}\n)\n"
                );
                send_write(&mut sock, FD_LOG, log_msg.as_bytes())?;
                sock.send(&ClientMessage::Done { exit_code: 1 })?;
                return Ok(());
            }

            // Handle \includegraphics{<path>} via VFS OPEN/READ/SEEN/CLOSE + GPIC/SPIC protocol.
            let mut image_path: Option<String> = None;
            if let Some(rest) = trimmed.strip_prefix("\\includegraphics{")
                && let Some((p, _)) = rest.split_once('}')
            {
                const FD_IMG: u32 = 5;
                image_path = Some(p.to_owned());
                sock.send(&ClientMessage::Open {
                    file_id: FD_IMG,
                    mode: OpenMode::Read,
                    path: p.to_owned(),
                })?;
                if matches!(sock.recv()?, ServerMessage::Done) {
                    let mut img_pos = 0u64;
                    while let Some(bytes) = read_with_fork_and_flush(&mut sock, FD_IMG, 1024)? {
                        if bytes.is_empty() {
                            break;
                        }
                        if bytes == b"\x00FLUSH\x00" {
                            input_buf.clear();
                            sock.read_pos.insert(FD_SRC, seen_pos as u32);
                            continue;
                        }
                        img_pos = img_pos.saturating_add(bytes.len() as u64);
                    }
                    sock.send(&ClientMessage::Seen {
                        file_id: FD_IMG,
                        byte_pos: img_pos,
                    })?;
                    sock.send(&ClientMessage::Close { file_id: FD_IMG })?;
                    let _ = sock.recv()?;
                }
                sock.send(&ClientMessage::GetPic {
                    path: p.to_owned(),
                    kind: 0,
                    page: 0,
                })?;
                match sock.recv()? {
                    ServerMessage::PicBounds(_) => {}
                    ServerMessage::Pass => {
                        sock.send(&ClientMessage::StorePic {
                            path: p.to_owned(),
                            kind: 0,
                            page: 0,
                            bounds: [0.0, 0.0, 120.0, 80.0],
                        })?;
                        let _ = sock.recv()?;
                    }
                    other => {
                        return Err(format!("unexpected GPIC response: {other:?}").into());
                    }
                }
            }

            page_num = page_num.saturating_add(1);
            let display_text = if image_path.is_some() {
                format!("ImagePage {page_num}")
            } else {
                trimmed.to_owned()
            };

            let mut xdv = XdvBuilder::new();
            xdv.bop(page_num as i32);
            xdv.select_font(1);
            let char_adv = pt_to_sp(6.0);
            let coords: Vec<(i32, i32)> = (0..display_text.chars().count())
                .map(|i| (i as i32 * char_adv, 0))
                .collect();
            let gids: Vec<u16> = display_text.chars().map(|c| c as u16).collect();
            let width = coords.len() as i32 * char_adv;
            xdv.text_and_glyphs(&display_text, width, &coords, &gids);
            if let Some(path) = &image_path {
                xdv.pic_file(0, [65536, 0, 0, 65536, 0, 0], 1, path);
            }
            xdv.eop();
            send_write(&mut sock, FD_XDV, &xdv.into_bytes())?;

            // Coordinates in SyncTeX match scene origin (72pt, 72pt).
            let h_sp = pt_to_sp(72.0);
            let v_sp = pt_to_sp(72.0);
            let synctex_sheet = format!(
                "{{{page_num}\n[1,{line_num}:{h_sp},{v_sp}:1000000,655360,0\n(1,{line_num}:{h_sp},{v_sp}:1000000,655360,0\nx1,{line_num},0:{h_sp},{v_sp}\n)\n]\n}}{page_num}\n"
            );
            send_write(&mut sock, FD_SYNCTEX, synctex_sheet.as_bytes())?;
        }
    }

    fn send_write(
        sock: &mut MockSocket,
        file_id: u32,
        data: &[u8],
    ) -> Result<(), Box<dyn std::error::Error>> {
        sock.send(&ClientMessage::Write {
            file_id,
            data: data.to_vec(),
        })?;
        match sock.recv()? {
            ServerMessage::Done => Ok(()),
            other => Err(format!("expected DONE after WRIT, got {other:?}").into()),
        }
    }

    /// Sends `READ` and transparently handles `FLSH` (flush sentinel) and `FORK` (real POSIX
    /// `fork()` + `SCM_RIGHTS` `CHLD` registration).
    fn read_with_fork_and_flush(
        sock: &mut MockSocket,
        file_id: u32,
        max_len: u32,
    ) -> Result<Option<Vec<u8>>, Box<dyn std::error::Error>> {
        loop {
            sock.send(&ClientMessage::Read { file_id, max_len })?;
            let msg = match sock.recv() {
                Ok(m) => m,
                Err(_) => return Ok(None),
            };
            match msg {
                ServerMessage::Flush => {
                    return Ok(Some(b"\x00FLUSH\x00".to_vec()));
                }
                ServerMessage::Fork => {
                    let (parent_end, child_end) = unix_socket_pair()?;
                    if sock.mode == HandshakeMode::TeXpresso {
                        texpresso_fork(sock, parent_end, child_end)?;
                        // Real workers drop their read-ahead after every fork.
                        return Ok(Some(b"\x00FLUSH\x00".to_vec()));
                    }
                    match fork_process()? {
                        ForkOutcome::Parent(child_pid) => {
                            // Parent freezes as a snapshot: pass `parent_end` to host via
                            // `CHLD` + `SCM_RIGHTS`, close its own copy of `parent_end` and
                            // `child_end`, and wait for the host to eventually send `FLSH` or
                            // terminate it with `SIGTERM`.
                            send_chld_unix(&sock.stream, child_pid, parent_end.as_raw_fd())?;
                            drop(parent_end);
                            drop(child_end);
                            // Wait until resumed (FLSH) or closed/terminated by host.
                            match sock.recv() {
                                Ok(ServerMessage::Flush) => {
                                    return Ok(Some(b"\x00FLUSH\x00".to_vec()));
                                }
                                Ok(ServerMessage::Done) => continue,
                                Ok(ServerMessage::Read { data }) => return Ok(Some(data)),
                                _ => exit_child_immediately(0),
                            }
                        }
                        ForkOutcome::Child => {
                            // Child continues compilation on `child_end`.
                            // No parent-death signal here: evicting the parent snapshot must not
                            // kill the running child.
                            drop(parent_end);
                            sock.stream = child_end;
                            match sock.recv() {
                                Ok(ServerMessage::Done) => continue, // re-issue READ
                                _ => exit_child_immediately(1),
                            }
                        }
                    }
                }
                ServerMessage::Read { data } => {
                    *sock.read_pos.entry(file_id).or_default() += data.len() as u32;
                    return Ok(Some(data));
                }
                ServerMessage::Done => {
                    continue;
                }
                other => {
                    return Err(format!("unexpected response to READ: {other:?}").into());
                }
            }
        }
    }

    fn self_config(max_snapshots: usize, mode: HandshakeMode) -> TexBridgeConfig {
        let exe = std::env::current_exe().expect("current_exe");
        let mut cfg = TexBridgeConfig::new(exe);
        cfg.worker_args = vec!["--hlx-mock-worker".to_owned()];
        cfg.handshake_mode = mode;
        cfg.max_snapshots = max_snapshots;
        cfg.termination_grace_period = Duration::from_millis(500);
        cfg
    }

    fn build_twenty_page_doc() -> String {
        let mut doc = String::new();
        doc.push_str("\\documentclass{article}\n");
        doc.push_str("\\usepackage{amsmath}\n");
        doc.push_str("\\title{HotLaTeX Benchmark}\n");
        doc.push_str("\\begin{document}\n");
        for p in 1..=20 {
            doc.push_str(&format!("Page {p} body content.\n"));
        }
        doc.push_str("\\end{document}\n");
        doc
    }

    fn page_text(page: &PageScene) -> String {
        page.items
            .iter()
            .filter_map(|item| match &item.kind {
                SceneKind::GlyphRun(run) => Some(run.unicode_text()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("")
    }

    fn wait_until_gone(pids: &[u32]) {
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while std::time::Instant::now() < deadline {
            if pids
                .iter()
                .all(|&pid| !is_process_alive(pid) && !is_zombie_process(pid))
            {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        for &pid in pids {
            assert!(
                !is_process_alive(pid),
                "process {pid} is still alive after reap"
            );
            assert!(
                !is_zombie_process(pid),
                "process {pid} is still a zombie after reap"
            );
        }
    }

    fn test_twenty_page_compile_and_page_15_rollback(mode: HandshakeMode) {
        let mut vfs = Vfs::new();
        let src = build_twenty_page_doc();
        let root = vfs
            .mount_file("main.tex", src.as_bytes().to_vec())
            .expect("mount");

        let mut backend = CheckpointedTexBackend::new(self_config(16, mode)).expect("new backend");
        backend.open_root(root, &vfs).expect("open_root");
        let cancel = CancelToken::new();

        let out1 = backend
            .converge_background(&vfs, &cancel)
            .expect("compile 1");
        assert_eq!(out1.pages.len(), 20, "expected 20 pages");
        assert!(out1.converged);
        assert!(
            backend.has_preamble_snapshot(),
            "preamble snapshot must exist"
        );
        assert!(
            backend.snapshot_count() <= 16,
            "snapshot count {} exceeded max_snapshots 16",
            backend.snapshot_count()
        );
        for page in &out1.pages {
            assert!(
                page.items.iter().all(|item| !item.span.is_detached()),
                "page {} had detached SpanId",
                page.page_index
            );
        }
        assert_eq!(page_text(&out1.pages[14]), "Page 15 body content.");

        // Edit page 15.
        let cur = String::from_utf8(vfs.read_bytes(root).expect("read").to_vec()).expect("utf8");
        let needle = "Page 15 body content.";
        let start = cur.find(needle).expect("find page 15");
        let summary = vfs
            .apply_edit(root, start..start + needle.len(), "Page 15 EDITED content.")
            .expect("edit");
        backend.notify_edit(&summary, &vfs);

        let out2 = backend
            .converge_background(&vfs, &cancel)
            .expect("compile 2");
        assert_eq!(out2.pages.len(), 20);
        assert_eq!(page_text(&out2.pages[14]), "Page 15 EDITED content.");

        let stats = backend.last_run_stats();
        assert_eq!(
            stats.resumed_from_snapshot,
            Some(14),
            "expected resume from snapshot 14, got {:?}",
            stats.resumed_from_snapshot
        );
        assert!(
            !stats.snapshots_killed_last_invalidation.is_empty(),
            "expected snapshots > page 15 to be killed"
        );
        wait_until_gone(&stats.snapshots_killed_last_invalidation);

        // Verify pages 1..=14 (0-based 0..14) were NOT re-executed.
        for p in 0..14u32 {
            assert!(
                !stats.pages_executed_this_run.contains(&p),
                "page index {p} should NOT have been re-executed"
            );
            assert_eq!(
                out1.pages[p as usize].pdf_hash,
                out2.pages[p as usize].pdf_hash
            );
        }
        assert_eq!(stats.pages_executed_this_run, vec![14, 15, 16, 17, 18, 19]);
        assert!(backend.snapshot_count() <= 16);
    }

    fn test_preamble_edit_invalidates_all_and_restarts(mode: HandshakeMode) {
        let mut vfs = Vfs::new();
        let src = build_twenty_page_doc();
        let root = vfs
            .mount_file("main.tex", src.as_bytes().to_vec())
            .expect("mount");

        let mut backend = CheckpointedTexBackend::new(self_config(16, mode)).expect("new backend");
        backend.open_root(root, &vfs).expect("open_root");
        let cancel = CancelToken::new();

        let out1 = backend
            .converge_background(&vfs, &cancel)
            .expect("compile 1");
        assert_eq!(out1.pages.len(), 20);
        let restarts_before = backend.last_run_stats().root_restarts;
        let old_pids = backend.snapshot_pids();
        assert!(!old_pids.is_empty());

        // Edit line 2 in preamble.
        let cur = String::from_utf8(vfs.read_bytes(root).expect("read").to_vec()).expect("utf8");
        let needle = "\\usepackage{amsmath}";
        let start = cur.find(needle).expect("find line 2");
        let summary = vfs
            .apply_edit(root, start..start + needle.len(), "\\usepackage{amssymb}")
            .expect("edit");
        backend.notify_edit(&summary, &vfs);

        let out2 = backend
            .converge_background(&vfs, &cancel)
            .expect("compile 2");
        assert_eq!(out2.pages.len(), 20);
        let stats = backend.last_run_stats();
        assert_eq!(stats.resumed_from_snapshot, None);
        assert_eq!(stats.root_restarts, restarts_before + 1);
        assert!(backend.has_preamble_snapshot());
        wait_until_gone(&old_pids);
    }

    fn test_drop_cleans_all_child_processes_zero_zombies(mode: HandshakeMode) {
        let mut vfs = Vfs::new();
        let src = build_twenty_page_doc();
        let root = vfs
            .mount_file("main.tex", src.as_bytes().to_vec())
            .expect("mount");

        let mut backend = CheckpointedTexBackend::new(self_config(16, mode)).expect("new backend");
        backend.open_root(root, &vfs).expect("open_root");
        let cancel = CancelToken::new();

        let out = backend.converge_background(&vfs, &cancel).expect("compile");
        assert_eq!(out.pages.len(), 20);
        let pids = backend.snapshot_pids();
        assert!(!pids.is_empty());

        drop(backend);
        wait_until_gone(&pids);
    }

    fn test_error_recovery_preserves_valid_snapshots(mode: HandshakeMode) {
        let mut vfs = Vfs::new();
        let src = build_twenty_page_doc();
        let root = vfs
            .mount_file("main.tex", src.as_bytes().to_vec())
            .expect("mount");

        let mut backend = CheckpointedTexBackend::new(self_config(16, mode)).expect("new backend");
        backend.open_root(root, &vfs).expect("open_root");
        let cancel = CancelToken::new();

        let out1 = backend
            .converge_background(&vfs, &cancel)
            .expect("compile 1");
        assert_eq!(out1.pages.len(), 20);

        // Inject \undefinedcmd on page 15.
        let cur = String::from_utf8(vfs.read_bytes(root).expect("read").to_vec()).expect("utf8");
        let needle = "Page 15 body content.";
        let start = cur.find(needle).expect("find page 15");
        let summary = vfs
            .apply_edit(root, start..start + needle.len(), "Page 15 \\undefinedcmd")
            .expect("edit");
        backend.notify_edit(&summary, &vfs);

        let err_out = backend
            .converge_background(&vfs, &cancel)
            .expect("error compile must not crash");
        assert!(!err_out.converged);
        let err_diag = err_out
            .diagnostics
            .iter()
            .find(|d| d.severity == Severity::Error)
            .expect("expected structured error diagnostic");
        assert_eq!(err_diag.code, DiagnosticCode::UnknownCommand);
        assert!(!err_diag.span.is_detached());
        assert_eq!(err_diag.location.map(|l| l.line), Some(18)); // 0-based line 18 == 1-based line 19

        // Pre-error snapshots (including 14) must survive.
        assert!(
            backend.snapshot_pages().contains(&14),
            "snapshot 14 must survive error on page 15; pages={:?}",
            backend.snapshot_pages()
        );

        // Fix the error and confirm smooth rollback from snapshot 14.
        let cur2 = String::from_utf8(vfs.read_bytes(root).expect("read").to_vec()).expect("utf8");
        let bad = "Page 15 \\undefinedcmd";
        let start2 = cur2.find(bad).expect("find bad");
        let summary2 = vfs
            .apply_edit(root, start2..start2 + bad.len(), "Page 15 FIXED.")
            .expect("fix");
        backend.notify_edit(&summary2, &vfs);

        let out3 = backend
            .converge_background(&vfs, &cancel)
            .expect("compile 3");
        assert!(out3.converged);
        assert_eq!(out3.pages.len(), 20);
        assert_eq!(page_text(&out3.pages[14]), "Page 15 FIXED.");
        assert_eq!(backend.last_run_stats().resumed_from_snapshot, Some(14));
    }

    fn test_spic_gpic_cache_and_content_hash_invalidation(mode: HandshakeMode) {
        let mut vfs = Vfs::new();
        let mut doc = String::new();
        doc.push_str("\\documentclass{article}\n");
        doc.push_str("\\begin{document}\n");
        doc.push_str("\\includegraphics{fig.png}\n");
        doc.push_str("Page 2 text.\n");
        doc.push_str("\\end{document}\n");
        let root = vfs
            .mount_file("main.tex", doc.as_bytes().to_vec())
            .expect("mount tex");
        let img = vfs
            .mount_file("fig.png", make_minimal_png(120, 80))
            .expect("mount png");

        let mut backend = CheckpointedTexBackend::new(self_config(16, mode)).expect("new backend");
        backend.open_root(root, &vfs).expect("open_root");
        let cancel = CancelToken::new();

        let out1 = backend
            .converge_background(&vfs, &cancel)
            .expect("compile 1");
        assert_eq!(out1.pages.len(), 2);
        assert_eq!(backend.last_run_stats().pic_cache_misses, 1);
        assert_eq!(backend.last_run_stats().pic_cache_hits, 0);

        // Force preamble restart while keeping fig.png unchanged -> GPIC cache hit!
        let cur = String::from_utf8(vfs.read_bytes(root).expect("read").to_vec()).expect("utf8");
        let s = vfs
            .apply_edit(
                root,
                0..cur.find('\n').expect("nl"),
                "\\documentclass[11pt]{article}",
            )
            .expect("edit");
        backend.notify_edit(&s, &vfs);
        let _ = backend
            .converge_background(&vfs, &cancel)
            .expect("compile 2");
        assert_eq!(backend.last_run_stats().pic_cache_hits, 1);
        assert_eq!(backend.last_run_stats().pic_cache_misses, 1);

        // Modify fig.png bytes -> ContentHash changes -> GPIC cache miss!
        let _ = vfs
            .set_overlay(img, make_minimal_png(200, 100))
            .expect("update png");
        backend.notify_vfs_change(&[img], &vfs);
        let _ = backend
            .converge_background(&vfs, &cancel)
            .expect("compile 3");
        assert_eq!(backend.last_run_stats().pic_cache_misses, 2);
    }

    fn test_compile_viewport_early_stop_and_converge(mode: HandshakeMode) {
        let mut vfs = Vfs::new();
        let src = build_twenty_page_doc();
        let root = vfs
            .mount_file("main.tex", src.as_bytes().to_vec())
            .expect("mount");

        let mut backend = CheckpointedTexBackend::new(self_config(16, mode)).expect("new backend");
        backend.open_root(root, &vfs).expect("open_root");
        let cancel = CancelToken::new();

        let vp = backend
            .compile_viewport(&vfs, 3, &cancel)
            .expect("viewport");
        assert_eq!(
            vp.pages.len(),
            4,
            "viewport_page=3 should stop after 4 pages"
        );
        assert!(!vp.converged);

        let full = backend
            .converge_background(&vfs, &cancel)
            .expect("converge");
        assert_eq!(full.pages.len(), 20);
        assert!(full.converged);
    }

    fn make_minimal_png(width: u32, height: u32) -> Vec<u8> {
        let mut out = Vec::with_capacity(33);
        out.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        out.extend_from_slice(&13u32.to_be_bytes());
        out.extend_from_slice(b"IHDR");
        out.extend_from_slice(&width.to_be_bytes());
        out.extend_from_slice(&height.to_be_bytes());
        out.extend_from_slice(&[8, 2, 0, 0, 0]);
        out.extend_from_slice(&0u32.to_be_bytes());
        out
    }
}

#[cfg(unix)]
fn main() {
    unix_suite::run_main();
}

#[cfg(not(unix))]
fn main() {}
