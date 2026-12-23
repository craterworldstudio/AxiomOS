//! AxiomOS Genesis Process — PID 1 Sovereign Root Task & CapGraph Shell Launcher
//!
//! Executes in Ring 3 (CPL=3). Initializes the Object-Oriented Structural Graph
//! ("CapGraph"), provides live interactive shell input, and dispatches standalone
//! C and x86_64 Assembly binaries from /bin with Capability Ledger enforcement.

#![no_std]
#![no_main]
#![allow(static_mut_refs, unused_imports, dead_code)]

use core::panic::PanicInfo;
use libaxiom::capability::*;
use libaxiom::console::{ConsoleWriter, ConsoleReader};
use libaxiom::fs::*;
use libaxiom::crypto::*;
use libaxiom::syscall::*;
use libaxiom::*;

pub struct SessionState {
    pub uid: u32,
    pub name: [u8; 32],
    pub name_len: usize,
    pub rights: u32,
    pub home: [u8; 32],
    pub home_len: usize,
}

impl SessionState {
    pub const fn root() -> Self {
        let mut name = [0u8; 32];
        let n = b"progen";
        let mut j = 0;
        while j < n.len() {
            name[j] = n[j];
            j += 1;
        }
        let mut home = [0u8; 32];
        let h = b"vaults/progen";
        let mut i = 0;
        while i < h.len() {
            home[i] = h[i];
            i += 1;
        }
        Self {
            uid: 1,
            name,
            name_len: n.len(),
            rights: 0b0111, // READ | WRITE | EXEC (no GRANT / raw Slot 7)
            home,
            home_len: h.len(),
        }
    }

    pub const fn genesis() -> Self {
        let mut name = [0u8; 32];
        let n = b"genesis";
        let mut j = 0;
        while j < n.len() {
            name[j] = n[j];
            j += 1;
        }
        let mut home = [0u8; 32];
        let h = b"vaults/progen";
        let mut i = 0;
        while i < h.len() {
            home[i] = h[i];
            i += 1;
        }
        Self {
            uid: 0,
            name,
            name_len: n.len(),
            rights: 0b1111, // Full sovereign authority
            home,
            home_len: h.len(),
        }
    }

    pub fn name_str(&self) -> &str {
        core::str::from_utf8(&self.name[..self.name_len]).unwrap_or("unknown")
    }

    pub fn home_str(&self) -> &str {
        core::str::from_utf8(&self.home[..self.home_len]).unwrap_or("vaults/progen")
    }
}

pub static mut CURRENT_SESSION: SessionState = SessionState::root();

/// Hardware-bound Genesis Seal state (rolling Exit Key + monotonic counter)
pub static mut GENESIS_EXIT_COUNTER: u64 = 1;
pub static mut GENESIS_EXIT_KEY: [u8; 16] = *b"AXIOM-INIT-00001";

fn load_genesis_seal() {
    let graph = unsafe { &mut GRAPH };
    if let Some(tok) = graph.lookup(0, "meta/genesis.seal") {
        let s = graph.nodes[tok.target_id].content_str().trim();
        let mut parts = s.split(':');
        if let (Some(cnt_s), Some(key_s)) = (parts.next(), parts.next()) {
            if let Some(cnt) = CapGraph::parse_u32(cnt_s) {
                let kb = key_s.as_bytes();
                if kb.len() == 16 {
                    unsafe {
                        GENESIS_EXIT_COUNTER = cnt as u64;
                        GENESIS_EXIT_KEY.copy_from_slice(kb);
                    }
                }
            }
        }
    }
}

fn rotate_genesis_exit_key() -> [u8; 16] {
    let mut cpu_hex = [0u8; 64];
    cpu_hardware_key(&mut cpu_hex);
    let next = unsafe {
        GENESIS_EXIT_COUNTER = GENESIS_EXIT_COUNTER.wrapping_add(1);
        let mut buf = [0u8; 88];
        buf[0..64].copy_from_slice(&cpu_hex);
        buf[64..80].copy_from_slice(&GENESIS_EXIT_KEY);
        buf[80..88].copy_from_slice(&GENESIS_EXIT_COUNTER.to_le_bytes());
        let digest = sha256_digest(&buf);
        let mut hex = [0u8; 64];
        hex_encode(&digest, &mut hex);
        let mut next = [0u8; 16];
        next.copy_from_slice(&hex[0..16]);
        GENESIS_EXIT_KEY = next;
        next
    };

    // Persist rotated seal to /meta/genesis.seal (counter:key)
    let mut seal_buf = [0u8; 32];
    let c_len = CapGraph::write_u32_dec(&mut seal_buf, unsafe { GENESIS_EXIT_COUNTER as u32 });
    seal_buf[c_len] = b':';
    seal_buf[c_len + 1..c_len + 17].copy_from_slice(&next);
    seal_buf[c_len + 17] = b'\n';
    let _ = unsafe { GRAPH.write_file(0, "meta/genesis.seal", &seal_buf[..c_len + 18]) };
    next
}

fn verify_user_password(user: &str, password: &[u8]) -> bool {
    let graph = unsafe { &mut GRAPH };
    let db_token = match graph.lookup(0, "meta/users.db") {
        Some(t) => t,
        None => return false,
    };
    let db_node = &graph.nodes[db_token.target_id];
    let db_str = db_node.content_str();
    let rec = match CapGraph::find_user(db_str, user) {
        Some(r) => r,
        None => return false,
    };

    let salt_b = rec.salt.as_bytes();
    let mut to_hash = [0u8; 96];
    let mut h_len = 0;
    to_hash[..salt_b.len()].copy_from_slice(salt_b);
    h_len += salt_b.len();
    let pw_len = core::cmp::min(password.len(), 96 - h_len);
    to_hash[h_len..h_len + pw_len].copy_from_slice(&password[..pw_len]);
    h_len += pw_len;

    let digest = sha256_digest(&to_hash[..h_len]);
    let mut hex_buf = [0u8; 64];
    hex_encode(&digest, &mut hex_buf);

    &hex_buf[..64] == rec.hash.as_bytes()
}

// User-space mailbox communication offsets (mapped inside Genesis VSpace at 0x600000)
pub const USER_MAILBOX_FLAG: *mut u32    = 0x600000 as *mut u32;
pub const USER_PROGRESS_COUNT: *mut u32  = 0x600004 as *mut u32;

// Memory region where userland binaries are loaded and executed
pub const USER_EXEC_BASE: *mut u8        = 0x500000 as *mut u8;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct CapKeyring {
    pub user_id: u32,
    pub rights: u32,
    pub storage_cap: u64,
    pub console_cap: u64,
    pub user_name: [u8; 32],
    pub stdin_cap: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct CapEntryInfoWithData {
    pub name: [u8; 32],
    pub is_dir: u32,
    pub data_len: u32,
    pub rights: u8,
    pub in_use: u8,
    pub _pad: [u8; 6],
    pub data: *const u8,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct CapMapContextWithData {
    pub entries: [CapEntryInfoWithData; 16],
    pub count: u32,
}

static mut MAP_CTX: CapMapContextWithData = CapMapContextWithData {
    entries: [CapEntryInfoWithData {
        name: [0; 32],
        is_dir: 0,
        data_len: 0,
        rights: 0,
        in_use: 0,
        _pad: [0; 6],
        data: core::ptr::null(),
    }; 16],
    count: 0,
};

#[repr(C)]
#[derive(Clone, Copy)]
pub struct CapBlobContext {
    pub data: [u8; 1024],
    pub length: u32,
    pub modified: u32,
}

static mut BLOB_CTX: CapBlobContext = CapBlobContext {
    data: [0; 1024],
    length: 0,
    modified: 0,
};

#[no_mangle]
#[link_section = ".text._start"]
pub extern "C" fn _start() -> ! {
    // 1. Verify Privilege Level: Must be running in Ring 3 (CPL == 3)
    let cs: u16;
    unsafe {
        core::arch::asm!("mov {0:x}, cs", out(reg) cs);
    }
    let cpl = (cs & 3) as u8;
    if cpl != 3 {
        loop { unsafe { core::arch::asm!("pause"); } }
    }

    // Check if re-entering in Live Shell Takeover Mode (Phase 7A/7B/7C)
    let signal = unsafe { core::ptr::read_volatile(USER_MAILBOX_FLAG) };
    if signal == 2 {
        unsafe { core::ptr::write_volatile(USER_MAILBOX_FLAG, 3); }

        ConsoleWriter::draw_banner();

        println!();
        ConsoleWriter::set_color(0x0000D2FF, 0x00101418); // Electric Cyan
        println!("AxiomOS Sovereign Microkernel Substrate (x86_64)");
        ConsoleWriter::set_color(0x00E0E0E0, 0x00101418); // Crisp Silver
        println!("PID 1 (genesis) initialized in Ring 3. Capability Graph mounted.");
        println!("Type 'help' for available system commands.");
        println!();

        // Initialize Sovereign Object-Oriented Structural Graph (CapGraph)
        unsafe { GRAPH.init(); }
        load_genesis_seal();

        let mut current_map = 0; // Map Node 0: Root Entry Map
        let mut cwd: [u8; 64] = [0; 64];
        cwd[0] = b'/';
        let mut cwd_len: usize = 1;

        // Default initial domain: vaults/progen
        if let Some(vr) = unsafe { GRAPH.lookup(0, "vaults/progen") } {
            if unsafe { GRAPH.nodes[vr.target_id].kind == GraphObjectKind::DirectoryMap } {
                current_map = vr.target_id;
                let vr_bytes = b"vaults/progen";
                cwd[..vr_bytes.len()].copy_from_slice(vr_bytes);
                cwd_len = vr_bytes.len();
            }
        }

        let mut line_buf = [0u8; 128];

        loop {
            reap_background_tasks();

            let sess = unsafe { &CURRENT_SESSION };
            if sess.uid == 0 {
                ConsoleWriter::set_color(0x00FFD166, 0x00101418); // Sovereign Amber
                if let Ok(p) = core::str::from_utf8(&cwd[..cwd_len]) {
                    print!("genesis@axiom:{}# ", p);
                } else {
                    print!("genesis@axiom:vaults/progen# ");
                }
            } else if sess.uid == 1 {
                ConsoleWriter::set_color(0x005CB3E6, 0x00101418); // Soft Sovereign Cyan
                if let Ok(p) = core::str::from_utf8(&cwd[..cwd_len]) {
                    print!("progen@axiom:{}# ", p);
                } else {
                    print!("progen@axiom:vaults/progen# ");
                }
            } else {
                ConsoleWriter::set_color(0x006EBA87, 0x00101418); // Calm Sage / Attenuation Green
                let uname = sess.name_str();
                if let Ok(p) = core::str::from_utf8(&cwd[..cwd_len]) {
                    print!("{}@axiom:{}$ ", uname, p);
                } else {
                    print!("{}@axiom:vaults/{}$ ", uname, uname);
                }
            }

            let len = match ConsoleReader::read_line_with_history(&mut line_buf, unsafe { &mut *core::ptr::addr_of_mut!(libaxiom::console::DEFAULT_HISTORY) }) {
                Some(l) => l,
                None => continue,
            };
            if len == 0 {
                continue;
            }

            let cmd_str = match core::str::from_utf8(&line_buf[..len]) {
                Ok(s) => s.trim(),
                Err(_) => continue,
            };

            execute_command(cmd_str, &mut current_map, &mut cwd, &mut cwd_len);
        }
    }

    // 2. Resolve Root Capabilities from Genesis CSpace
    let root_cnode = CNodeCap::from_handle(CapHandle::new(ROOT_SLOT_CNODE as u32, 1));
    let console_ep = EndpointCap::from_handle(CapHandle::new(ROOT_SLOT_CONSOLE as u32, 1));

    // 3. Perform Initial Rendezvous with Supervisor via Native Syscall (0x1337BEEF)
    let _ = console_ep.send(0x1337_BEEF);

    // 4. Exercise Capability Derivation in Ring 3: Mint attenuated child capability
    let _ = root_cnode.mint(6, Rights::READ);

    // 5. Stress Testing: 50 Rapid Fast-Path Syscalls under active timer IRQ
    let invalid_handle = CapHandle::new(999, 1);
    for _ in 0..50 {
        let _ = EndpointCap(invalid_handle).send(0);
    }

    // 6. High-Frequency Progress Loop: Test multi-tick preemption
    loop {
        unsafe {
            let count = core::ptr::read_volatile(USER_PROGRESS_COUNT);
            core::ptr::write_volatile(USER_PROGRESS_COUNT, count.wrapping_add(1));

            let signal = core::ptr::read_volatile(USER_MAILBOX_FLAG);
            if signal == 1 {
                let supervisor_ptr = 0x100000 as *const u64;
                let _val = core::ptr::read_volatile(supervisor_ptr);
            }

            core::arch::asm!("pause");
        }
    }
}

#[panic_handler]
fn panic(_info: &PanicInfo) -> ! {
    loop {
        unsafe { core::arch::asm!("pause"); }
    }
}

static mut BG_PIDS: [u32; 16] = [0; 16];

fn reap_background_tasks() {
    let mut procs = [libaxiom::syscall::ProcessInfo {
        pid: 0, ppid: 0, state: 0, _pad: 0, cr3: 0, name: [0; 32],
    }; 32];
    let count = match unsafe { libaxiom::syscall::task_list(procs.as_mut_ptr(), 32) } {
        Ok(c) => c as usize,
        Err(_) => return,
    };

    unsafe {
        for bg in BG_PIDS.iter_mut() {
            if *bg == 0 { continue; }
            let target_pid = *bg;
            let mut found = false;
            let mut is_terminated = false;
            for p in &procs[..count] {
                if p.pid == target_pid {
                    found = true;
                    if p.state == 5 {
                        is_terminated = true;
                    }
                    break;
                }
            }

            if is_terminated {
                let _ = libaxiom::syscall::task_wait(target_pid, core::ptr::null_mut());
                ConsoleWriter::set_color(0x007C8C9E, 0x00101418); // Muted Slate
                println!("[Process PID {} completed]", target_pid);
                ConsoleWriter::set_color(0x00D8DEE9, 0x00101418);
                *bg = 0;
            } else if !found {
                *bg = 0;
            }
        }
    }
}

fn execute_command(input: &str, current_map: &mut usize, cwd: &mut [u8; 64], cwd_len: &mut usize) {
    if input.is_empty() {
        return;
    }

    // 1. Check for `curr ` prefix override
    if input == "curr" || input == "curr -h" || input == "curr --help" {
        ConsoleWriter::set_color(0x00FFD166, 0x00101418); // Gold Yellow
        println!("Usage: curr <command> [args...]");
        ConsoleWriter::set_color(0x00E0E0E0, 0x00101418); // Silver
        println!("Execute binary with caller's current keyrings (ledger bypassed).");
        println!("Options:");
        println!("  -h, --help    Show this command reference manual");
        return;
    }

    let (is_curr, effective_input) = if input.starts_with("curr ") {
        (true, input[5..].trim())
    } else {
        (false, input)
    };

    let is_background = effective_input.ends_with('&');
    let effective_input = if is_background {
        effective_input[..effective_input.len() - 1].trim()
    } else {
        effective_input
    };

    if effective_input.is_empty() {
        return;
    }

    // Check for Shell Pipeline operator `|`
    if let Some(pipe_idx) = effective_input.find('|') {
        let left_part = effective_input[..pipe_idx].trim();
        let right_part = effective_input[pipe_idx + 1..].trim();
        if left_part.is_empty() || right_part.is_empty() {
            ConsoleWriter::set_color(0x00FF4B4B, 0x00101418);
            println!("axiom: syntax error near unexpected token '|'");
            ConsoleWriter::set_color(0x00D8DEE9, 0x00101418);
            return;
        }

        // Parse left command & args
        let mut left_parts = left_part.splitn(2, ' ');
        let left_raw_cmd = left_parts.next().unwrap_or("");
        let left_raw_args = left_parts.next().unwrap_or("").trim();
        let mut left_kill_buf = [0u8; 64];
        let (left_cmd, left_args) = if left_raw_cmd == "ps" {
            ("proc", if left_raw_args.is_empty() { "list" } else { left_raw_args })
        } else if left_raw_cmd == "kill" {
            let pfx = b"kill ";
            left_kill_buf[..pfx.len()].copy_from_slice(pfx);
            let ab = left_raw_args.as_bytes();
            let ab_len = core::cmp::min(ab.len(), 64 - pfx.len());
            left_kill_buf[pfx.len()..pfx.len() + ab_len].copy_from_slice(&ab[..ab_len]);
            let total = pfx.len() + ab_len;
            ("proc", core::str::from_utf8(&left_kill_buf[..total]).unwrap_or("kill"))
        } else {
            (left_raw_cmd, left_raw_args)
        };

        // Parse right command & args
        let mut right_parts = right_part.splitn(2, ' ');
        let right_raw_cmd = right_parts.next().unwrap_or("");
        let right_raw_args = right_parts.next().unwrap_or("").trim();
        let mut right_kill_buf = [0u8; 64];
        let (right_cmd, right_args) = if right_raw_cmd == "ps" {
            ("proc", if right_raw_args.is_empty() { "list" } else { right_raw_args })
        } else if right_raw_cmd == "kill" {
            let pfx = b"kill ";
            right_kill_buf[..pfx.len()].copy_from_slice(pfx);
            let ab = right_raw_args.as_bytes();
            let ab_len = core::cmp::min(ab.len(), 64 - pfx.len());
            right_kill_buf[pfx.len()..pfx.len() + ab_len].copy_from_slice(&ab[..ab_len]);
            let total = pfx.len() + ab_len;
            ("proc", core::str::from_utf8(&right_kill_buf[..total]).unwrap_or("kill"))
        } else {
            (right_raw_cmd, right_raw_args)
        };

        // Create Channel
        let (read_cap, write_cap) = match unsafe { channel_create() } {
            Ok(caps) => caps,
            Err(_) => {
                ConsoleWriter::set_color(0x00FF4B4B, 0x00101418);
                println!("axiom: failed to create pipeline channel");
                ConsoleWriter::set_color(0x00D8DEE9, 0x00101418);
                return;
            }
        };

        // Spawn Left: stdout redirected to write_cap.0
        let left_pid = match dispatch_binary(left_cmd, left_args, current_map, cwd, cwd_len, is_curr, false, write_cap.0, 0) {
            Ok(pid) => pid,
            Err(err_msg) => {
                ConsoleWriter::set_color(0x00FF4B4B, 0x00101418);
                println!("axiom: {}: {}", left_cmd, err_msg);
                ConsoleWriter::set_color(0x00D8DEE9, 0x00101418);
                unsafe {
                    let _ = libaxiom::syscall::invoke_short(write_cap.0, libaxiom::syscall::OP_DELETE, 0, 0);
                    let _ = libaxiom::syscall::invoke_short(read_cap.0, libaxiom::syscall::OP_DELETE, 0, 0);
                }
                return;
            }
        };

        // Spawn Right: stdin redirected to read_cap.0, stdout remains Console
        let right_pid = match dispatch_binary(right_cmd, right_args, current_map, cwd, cwd_len, is_curr, false, 0, read_cap.0) {
            Ok(pid) => pid,
            Err(err_msg) => {
                ConsoleWriter::set_color(0x00FF4B4B, 0x00101418);
                println!("axiom: {}: {}", right_cmd, err_msg);
                ConsoleWriter::set_color(0x00D8DEE9, 0x00101418);
                unsafe {
                    let _ = libaxiom::syscall::task_kill(left_pid);
                    let _ = libaxiom::syscall::task_wait(left_pid, core::ptr::null_mut());
                    let _ = libaxiom::syscall::invoke_short(write_cap.0, libaxiom::syscall::OP_DELETE, 0, 0);
                    let _ = libaxiom::syscall::invoke_short(read_cap.0, libaxiom::syscall::OP_DELETE, 0, 0);
                }
                return;
            }
        };

        // Genesis drops its write capability so that left_pid is the sole writer.
        unsafe {
            let _ = libaxiom::syscall::invoke_short(write_cap.0, libaxiom::syscall::OP_DELETE, 0, 0);
        }

        // Wait for both pipeline stages
        let _ = unsafe { task_wait(left_pid, core::ptr::null_mut()) };
        let _ = unsafe { task_wait(right_pid, core::ptr::null_mut()) };

        // Clean up read handle from Genesis CNode
        unsafe {
            let _ = libaxiom::syscall::invoke_short(read_cap.0, libaxiom::syscall::OP_DELETE, 0, 0);
        }
        return;
    }

    // 2. Split command name and arguments
    let mut parts = effective_input.splitn(2, ' ');
    let raw_cmd = parts.next().unwrap_or("");
    let raw_arg_str = parts.next().unwrap_or("").trim();

    // Map aliases: ps -> proc list, kill <pid> -> proc kill <pid>, .sh -> sh, .c -> crun
    let mut kill_buf = [0u8; 64];
    let mut script_buf = [0u8; 128];
    let (cmd, arg_str) = if raw_cmd == "ps" {
        ("proc", if raw_arg_str.is_empty() { "list" } else { raw_arg_str })
    } else if raw_cmd == "kill" {
        let pfx = b"kill ";
        kill_buf[..pfx.len()].copy_from_slice(pfx);
        let ab = raw_arg_str.as_bytes();
        let ab_len = core::cmp::min(ab.len(), 64 - pfx.len());
        kill_buf[pfx.len()..pfx.len() + ab_len].copy_from_slice(&ab[..ab_len]);
        let total = pfx.len() + ab_len;
        ("proc", core::str::from_utf8(&kill_buf[..total]).unwrap_or("kill"))
    } else if raw_cmd.ends_with(".sh") {
        let cmd_b = raw_cmd.as_bytes();
        let mut pos = 0;
        script_buf[pos..pos + cmd_b.len()].copy_from_slice(cmd_b);
        pos += cmd_b.len();
        if !raw_arg_str.is_empty() {
            script_buf[pos] = b' ';
            pos += 1;
            let ab = raw_arg_str.as_bytes();
            let ab_len = core::cmp::min(ab.len(), 128 - pos);
            script_buf[pos..pos + ab_len].copy_from_slice(&ab[..ab_len]);
            pos += ab_len;
        }
        ("sh", core::str::from_utf8(&script_buf[..pos]).unwrap_or(raw_cmd))
    } else if raw_cmd.ends_with(".c") {
        let cmd_b = raw_cmd.as_bytes();
        let mut pos = 0;
        script_buf[pos..pos + cmd_b.len()].copy_from_slice(cmd_b);
        pos += cmd_b.len();
        if !raw_arg_str.is_empty() {
            script_buf[pos] = b' ';
            pos += 1;
            let ab = raw_arg_str.as_bytes();
            let ab_len = core::cmp::min(ab.len(), 128 - pos);
            script_buf[pos..pos + ab_len].copy_from_slice(&ab[..ab_len]);
            pos += ab_len;
        }
        ("crun", core::str::from_utf8(&script_buf[..pos]).unwrap_or(raw_cmd))
    } else {
        (raw_cmd, raw_arg_str)
    };

    // 3. Handle built-in shell navigation and inspection commands
    match cmd {
        "help" => {
            if arg_str == "-h" || arg_str == "--help" {
                ConsoleWriter::set_color(0x00FFD166, 0x00101418);
                println!("Usage: help [options]");
                ConsoleWriter::set_color(0x00E0E0E0, 0x00101418);
                println!("Display the master command reference manual for AxiomOS.");
                println!("Options:");
                println!("  -h, --help    Show this command reference manual");
                println!("Tip: Run any command with -h (e.g. ls -h, cd -h) for dedicated help.");
                println!("Tip: Append '&' to run any command concurrently in background (e.g. worker 40 &).");
                return;
            }
            ConsoleWriter::set_color(0x00FFD166, 0x00101418); // Gold Yellow
            println!("AxiomOS Built-in Commands:");
            ConsoleWriter::set_color(0x00E0E0E0, 0x00101418); // Silver
            println!("  help                 - Display this command reference manual");
            println!("  status / icap        - Inspect CSpace authority and security invariants");
            println!("  cd <path>            - Change working directory");
            println!("  pwd                  - Print current directory path");
            println!("  mkdir <dir>          - Create a capability directory map");
            println!("  touch <file>         - Create an empty file blob");
            println!("  rm <path>            - Remove a file or empty directory");
            println!("  cp <src> <dst>       - Copy a file");
            println!("  mv <src> <dst>       - Move or rename a file");
            println!("  clear                - Clear console canvas");
            println!("  su [user]            - Switch active user identity (prompts for password)");
            println!("  useradd <user>       - Add a new sovereign user account (UID 0 only)");
            println!("  passwd [user]        - Change user authentication password");
            println!("  logout / exit        - Switch back to root / terminate session");
            println!("  reboot               - Trigger hardware system reboot");
            println!("  shutdown / poweroff  - Cleanly power down substrate / hypervisor");
            println!("  kpanic [scenario]    - Test Kernel Panic diagnostics (assert/gpf/pf/df/div0)");
            println!("  ps                   - Inspect active tasks (alias for 'proc list')");
            println!("  kill <pid>           - Terminate task by PID (alias for 'proc kill')");
            println!();
            ConsoleWriter::set_color(0x0000D2FF, 0x00101418); // Cyan
            println!("Available Executables (/apps/sys):");
            ConsoleWriter::set_color(0x00E0E0E0, 0x00101418);

            // Dynamically execute all binaries registered in /apps/sys with -dh
            let graph = unsafe { &mut GRAPH };
            if let Some(bin_token) = graph.lookup(0, "apps/sys") {
                let bin_node = &graph.nodes[bin_token.target_id];
                if bin_node.kind == GraphObjectKind::DirectoryMap {
                    for link in bin_node.entries.iter() {
                        if link.in_use {
                            let target = &graph.nodes[link.token.target_id];
                            if target.kind == GraphObjectKind::Blob && target.data_len > 0 {
                                let mut arg0 = [0u8; 32];
                                let nlen = core::cmp::min(link.name_len, 31);
                                arg0[..nlen].copy_from_slice(&link.name[..nlen]);

                                let mut arg1 = [0u8; 8];
                                arg1[..3].copy_from_slice(b"-dh");

                                let spawn_params = TaskSpawnParams {
                                    binary_ptr: target.data_ptr as u64,
                                    binary_len: target.data_len as u64,
                                    user_id: 0,
                                    rights: 0b1111,
                                    storage_cap: &raw const MAP_CTX as u64,
                                    console_cap: 0x100000005,
                                    user_name: [0; 32],
                                    map_ctx_ptr: &raw const MAP_CTX as u64,
                                    blob_ctx_ptr: 0,
                                    argc: 2,
                                    argv_ptrs: [arg0.as_ptr() as u64, arg1.as_ptr() as u64, 0, 0, 0, 0, 0, 0],
                                    stdin_cap: 0x100000006,
                                };

                                let spawn_res = unsafe { task_spawn(&spawn_params) };
                                match spawn_res {
                                    Ok(pid) => {
                                        let _wait_res = unsafe { task_wait(pid, core::ptr::null_mut()) };
                                    },
                                    Err(err) => {
                                        println!("  [spawn failed for {}: {:?}]", link.name_str(), err);
                                    }
                                }
                            }
                        }
                    }
                }
            } else {
                println!("  [apps/sys not found in CapGraph!]");
            }

            ConsoleWriter::set_color(0x002EE59D, 0x00101418); // Emerald
            println!();
            println!("Ledger Override:");
            ConsoleWriter::set_color(0x00E0E0E0, 0x00101418);
            println!("  curr <command>       - Execute binary with caller's current keyrings (ledger bypassed)");
            return;
        },
        "status" | "info" | "icap" => {
            if arg_str == "-h" || arg_str == "--help" {
                ConsoleWriter::set_color(0x00FFD166, 0x00101418);
                println!("Usage: status [options] (or icap, info)");
                ConsoleWriter::set_color(0x00E0E0E0, 0x00101418);
                println!("Inspect CSpace authority inventory and substrate security invariants.");
                println!("Options:");
                println!("  -h, --help    Show this command reference manual");
                return;
            }
            let sess = unsafe { &CURRENT_SESSION };
            let has_grant = (sess.rights & 0b1000) != 0;
            ConsoleWriter::set_color(0x002EE59D, 0x00101418); // Emerald Green
            println!("[ ACTIVE SESSION AUTHORITY ]");
            ConsoleWriter::set_color(0x00E0E0E0, 0x00101418);
            println!("  Principal:    {} (UID: {})", sess.name_str(), sess.uid);
            println!("  Home Vault:   /{}", sess.home_str());
            println!("  Rights Mask:  0b{:04b} [{}]", sess.rights, if has_grant { "ALL / SOVEREIGN" } else if sess.uid <= 1 { "READ|WRITE|EXEC (PROGEN)" } else { "READ|WRITE (ATTENUATED)" });
            println!("  Slot 5 (OUT): EndpointCap  - Console / Video Subsystem (1280x720)");
            println!("  Slot 6 (IN):  EndpointCap  - Keyboard Input Stream");
            if has_grant {
                println!("  Slot 7 (RAW): EndpointCap  - ATA Storage Drive (GRANTED)");
            } else {
                ConsoleWriter::set_color(0x00FFD166, 0x00101418);
                println!("  Slot 7 (RAW): [STRIPPED]   - No raw disk access in child CNodes");
                ConsoleWriter::set_color(0x00E0E0E0, 0x00101418);
            }
            ConsoleWriter::set_color(0x002EE59D, 0x00101418);
            println!("[ SECURITY INVARIANTS ]");
            ConsoleWriter::set_color(0x00E0E0E0, 0x00101418);
            println!("  Filesystem: Object-Oriented Structural Graph (Zero Ambient Root)");
            println!("  Privilege Level: Ring 3 User Mode (CPL = 3)");
            println!("  Ledger Security: Attenuated Least-Privilege Execution (/meta/caps.ledger)");
            println!("  Genesis Seal: Hardware CPUID Key + Rolling Exit Key");
            return;
        },
        "cd" => {
            if arg_str == "-h" || arg_str == "--help" {
                ConsoleWriter::set_color(0x00FFD166, 0x00101418);
                println!("Usage: cd [path] [options]");
                ConsoleWriter::set_color(0x00E0E0E0, 0x00101418);
                println!("Change current working capability directory map.");
                println!("Options:");
                println!("  -h, --help    Show this command reference manual");
                println!("  ..            Move up one directory level (supports multi-level ../..)");
                println!("  ~             Navigate to user personal vault");
                return;
            }
            let sess = unsafe { &CURRENT_SESSION };
            let cur_str = core::str::from_utf8(&cwd[..*cwd_len]).unwrap_or("/");
            let target_input = if arg_str.is_empty() { "~" } else { arg_str };
            let (res_buf, res_len) = resolve_path(cur_str, target_input, sess.home_str());
            let res_str = core::str::from_utf8(&res_buf[..res_len]).unwrap_or("/");

            // Capability boundary check: non-root cannot enter /vaults/root
            if sess.uid != 0 && (res_str == "vaults/root" || res_str.starts_with("vaults/root/")) {
                ConsoleWriter::set_color(0x00FF4B4B, 0x00101418);
                println!("cd: permission denied: insufficient capability rights for /vaults/root");
                ConsoleWriter::set_color(0x00D8DEE9, 0x00101418);
                return;
            }

            if res_str == "/" {
                *current_map = 0;
                cwd[0] = b'/';
                *cwd_len = 1;
            } else if let Some(token) = unsafe { GRAPH.lookup(0, res_str) } {
                if unsafe { GRAPH.nodes[token.target_id].kind == GraphObjectKind::DirectoryMap } {
                    *current_map = token.target_id;
                    cwd[..res_len].copy_from_slice(&res_buf[..res_len]);
                    *cwd_len = res_len;
                } else {
                    println!("cd: {}: Not a directory", arg_str);
                }
            } else {
                println!("cd: {}: No such file or directory", arg_str);
            }
            return;
        },
        "su" => {
            if arg_str == "-h" || arg_str == "--help" {
                ConsoleWriter::set_color(0x00FFD166, 0x00101418);
                println!("Usage: su [username] [options]");
                ConsoleWriter::set_color(0x00E0E0E0, 0x00101418);
                println!("Switch active user identity and capability session.");
                println!("Options:");
                println!("  -h, --help    Show this command reference manual");
                return;
            }
            let target = if arg_str.is_empty() { "progen" } else { arg_str.trim() };
            let caller_uid = unsafe { CURRENT_SESSION.uid };

            // Block unprivileged users from escalating to progen or genesis
            if caller_uid >= 1000 && (target == "progen" || target == "genesis" || target == "root") {
                ConsoleWriter::set_color(0x00FF4B4B, 0x00101418);
                println!("su: permission denied: unprivileged users cannot switch to '{}'", target);
                ConsoleWriter::set_color(0x00D8DEE9, 0x00101418);
                return;
            }

            // Hardware-bound multi-factor authentication for the `genesis` system account
            if target == "genesis" {
                print!("System Password: ");
                let mut pw_buf = [0u8; 64];
                let pw_len = match ConsoleReader::read_password(&mut pw_buf, true) {
                    Some(l) => l,
                    None => return,
                };
                if !verify_user_password("progen", &pw_buf[..pw_len]) {
                    ConsoleWriter::set_color(0x00FF4B4B, 0x00101418);
                    println!("su: genesis seal rejected (invalid system password)");
                    ConsoleWriter::set_color(0x00D8DEE9, 0x00101418);
                    return;
                }

                let mut cpu_hex = [0u8; 64];
                cpu_hardware_key(&mut cpu_hex);
                let cpu_prefix = core::str::from_utf8(&cpu_hex[..16]).unwrap_or("0000000000000000");
                print!("Previous Exit Key (CPU {}): ", cpu_prefix);
                let mut ek_buf = [0u8; 32];
                let ek_len = match ConsoleReader::read_password(&mut ek_buf, true) {
                    Some(l) => l,
                    None => return,
                };
                let valid = unsafe { ek_len == 16 && &ek_buf[..16] == &GENESIS_EXIT_KEY[..] };
                if !valid {
                    ConsoleWriter::set_color(0x00FF4B4B, 0x00101418);
                    println!("su: genesis seal rejected (invalid or stale exit key)");
                    ConsoleWriter::set_color(0x00D8DEE9, 0x00101418);
                    return;
                }

                unsafe { CURRENT_SESSION = SessionState::genesis(); }
                ConsoleWriter::set_color(0x006EBA87, 0x00101418);
                println!("Genesis Seal verified (Password + CPUID + Exit Key). Sovereign mode active.");
                ConsoleWriter::set_color(0x00D8DEE9, 0x00101418);
                return;
            }

            let graph = unsafe { &mut GRAPH };
            let db_token = match graph.lookup(0, "meta/users.db") {
                Some(t) => t,
                None => {
                    println!("su: /meta/users.db not found");
                    return;
                }
            };
            let db_node = &graph.nodes[db_token.target_id];
            let db_str = db_node.content_str();
            let rec = match CapGraph::find_user(db_str, target) {
                Some(r) => r,
                None => {
                    ConsoleWriter::set_color(0x00FF4B4B, 0x00101418);
                    println!("su: user '{}' does not exist", target);
                    ConsoleWriter::set_color(0x00D8DEE9, 0x00101418);
                    return;
                }
            };

            print!("Password: ");
            let mut pw_buf = [0u8; 64];
            let pw_len = match ConsoleReader::read_password(&mut pw_buf, true) {
                Some(l) => l,
                None => return,
            };

            if verify_user_password(target, &pw_buf[..pw_len]) {
                let sess = unsafe { &mut CURRENT_SESSION };
                sess.uid = rec.uid;
                sess.name = [0; 32];
                let ub = rec.username.as_bytes();
                let ulen = core::cmp::min(ub.len(), 31);
                sess.name[..ulen].copy_from_slice(&ub[..ulen]);
                sess.name_len = ulen;
                sess.rights = rec.rights;
                sess.home = [0; 32];
                let hb = rec.home.as_bytes();
                let hlen = core::cmp::min(hb.len(), 31);
                sess.home[..hlen].copy_from_slice(&hb[..hlen]);
                sess.home_len = hlen;

                // Update CWD to user's home
                if let Some(t) = graph.lookup(0, rec.home) {
                    if graph.nodes[t.target_id].kind == GraphObjectKind::DirectoryMap {
                        *current_map = t.target_id;
                        cwd[..hlen].copy_from_slice(&hb[..hlen]);
                        *cwd_len = hlen;
                    }
                }
                ConsoleWriter::set_color(0x006EBA87, 0x00101418);
                println!("Authentication successful. Switched to user '{}'.", target);
                ConsoleWriter::set_color(0x00D8DEE9, 0x00101418);
            } else {
                ConsoleWriter::set_color(0x00FF4B4B, 0x00101418);
                println!("su: Authentication failure");
                ConsoleWriter::set_color(0x00D8DEE9, 0x00101418);
            }
            return;
        },
        "useradd" => {
            if arg_str == "-h" || arg_str == "--help" || arg_str.is_empty() {
                ConsoleWriter::set_color(0x00FFD166, 0x00101418);
                println!("Usage: useradd <username> [options]");
                ConsoleWriter::set_color(0x00E0E0E0, 0x00101418);
                println!("Create a new sovereign user account with an isolated personal vault.");
                println!("Options:");
                println!("  -h, --help    Show this command reference manual");
                return;
            }
            let sess = unsafe { &CURRENT_SESSION };
            if sess.uid > 1 {
                ConsoleWriter::set_color(0x00FF4B4B, 0x00101418);
                println!("useradd: Permission denied (UID 0 required)");
                ConsoleWriter::set_color(0x00D8DEE9, 0x00101418);
                return;
            }

            let new_user = arg_str.trim();
            if new_user.len() > 16 || new_user.contains(':') || new_user.contains('/') {
                println!("useradd: Invalid username '{}'", new_user);
                return;
            }

            let graph = unsafe { &mut GRAPH };
            let db_token = match graph.lookup(0, "meta/users.db") {
                Some(t) => t,
                None => {
                    println!("useradd: /meta/users.db not found");
                    return;
                }
            };
            let db_node = &graph.nodes[db_token.target_id];
            let db_str = db_node.content_str();
            if CapGraph::find_user(db_str, new_user).is_some() {
                println!("useradd: user '{}' already exists", new_user);
                return;
            }

            // Find next UID (>= 1000)
            let mut max_uid = 999u32;
            for line in db_str.lines() {
                let l = line.trim();
                if l.is_empty() || l.starts_with('#') { continue; }
                let mut parts = l.split(':');
                let _ = parts.next();
                if let Some(uid_s) = parts.next() {
                    if let Some(u) = CapGraph::parse_u32(uid_s) {
                        if u > max_uid { max_uid = u; }
                    }
                }
            }
            let new_uid = max_uid + 1;

            print!("New password: ");
            let mut pw1_buf = [0u8; 64];
            let pw1_len = match ConsoleReader::read_password(&mut pw1_buf, true) {
                Some(l) => l,
                None => return,
            };
            print!("Retype password: ");
            let mut pw2_buf = [0u8; 64];
            let pw2_len = match ConsoleReader::read_password(&mut pw2_buf, true) {
                Some(l) => l,
                None => return,
            };

            if pw1_len != pw2_len || &pw1_buf[..pw1_len] != &pw2_buf[..pw2_len] {
                ConsoleWriter::set_color(0x00FF4B4B, 0x00101418);
                println!("useradd: passwords do not match");
                ConsoleWriter::set_color(0x00D8DEE9, 0x00101418);
                return;
            }

            // Generate salt
            let mut salt = [0u8; 16];
            salt.copy_from_slice(b"0102030405060708");
            let u_rem = new_uid;
            for k in 0..4 {
                let nib = ((u_rem >> (k * 4)) & 0x0F) as u8;
                salt[15 - k] = if nib < 10 { b'0' + nib } else { b'a' + (nib - 10) };
            }

            // Compute SHA-256
            let mut to_hash = [0u8; 96];
            to_hash[..16].copy_from_slice(&salt);
            to_hash[16..16 + pw1_len].copy_from_slice(&pw1_buf[..pw1_len]);
            let digest = sha256_digest(&to_hash[..16 + pw1_len]);
            let mut hash_hex = [0u8; 64];
            hex_encode(&digest, &mut hash_hex);

            // Append to db
            let mut new_db = [0u8; 1024];
            let clean_str = db_str.trim_matches('\0').trim();
            let old_b = clean_str.as_bytes();
            let mut d_len = core::cmp::min(old_b.len(), 800);
            new_db[..d_len].copy_from_slice(&old_b[..d_len]);
            if d_len > 0 && new_db[d_len - 1] != b'\n' {
                new_db[d_len] = b'\n';
                d_len += 1;
            }

            let nb = new_user.as_bytes();
            new_db[d_len..d_len + nb.len()].copy_from_slice(nb); d_len += nb.len();
            new_db[d_len] = b':'; d_len += 1;
            d_len += CapGraph::write_u32_dec(&mut new_db[d_len..], new_uid);
            new_db[d_len] = b':'; d_len += 1;
            new_db[d_len..d_len + 16].copy_from_slice(&salt); d_len += 16;
            new_db[d_len] = b':'; d_len += 1;
            new_db[d_len..d_len + 64].copy_from_slice(&hash_hex); d_len += 64;
            let h_pfx = b":vaults/";
            new_db[d_len..d_len + h_pfx.len()].copy_from_slice(h_pfx); d_len += h_pfx.len();
            new_db[d_len..d_len + nb.len()].copy_from_slice(nb); d_len += nb.len();
            let r_sfx = b":3\n";
            new_db[d_len..d_len + r_sfx.len()].copy_from_slice(r_sfx); d_len += r_sfx.len();

            let _ = graph.write_file(0, "meta/users.db", &new_db[..d_len]);

            // Create personal vault directory map: vaults/<new_user>
            if let Some(vt) = graph.lookup(0, "vaults") {
                let _map_id = graph.add_map(vt.target_id, new_user, RIGHTS_ALL);
                let mut welcome_path = [0u8; 48];
                let mut wp_len = 0;
                let pfx = b"vaults/";
                welcome_path[..pfx.len()].copy_from_slice(pfx); wp_len += pfx.len();
                welcome_path[wp_len..wp_len + nb.len()].copy_from_slice(nb); wp_len += nb.len();
                let sfx = b"/welcome.txt";
                welcome_path[wp_len..wp_len + sfx.len()].copy_from_slice(sfx); wp_len += sfx.len();
                if let Ok(wp_str) = core::str::from_utf8(&welcome_path[..wp_len]) {
                    let _ = graph.write_file(0, wp_str, b"Welcome to your sovereign personal vault space.\n");
                }
            }

            ConsoleWriter::set_color(0x006EBA87, 0x00101418);
            println!("useradd: user '{}' created with UID {}", new_user, new_uid);
            ConsoleWriter::set_color(0x00D8DEE9, 0x00101418);
            return;
        },
        "passwd" => {
            if arg_str == "-h" || arg_str == "--help" {
                ConsoleWriter::set_color(0x00FFD166, 0x00101418);
                println!("Usage: passwd [username] [options]");
                ConsoleWriter::set_color(0x00E0E0E0, 0x00101418);
                println!("Change user authentication password.");
                println!("Options:");
                println!("  -h, --help    Show this command reference manual");
                return;
            }
            let sess = unsafe { &CURRENT_SESSION };
            let target = if arg_str.is_empty() { sess.name_str() } else { arg_str.trim() };
            if target != sess.name_str() && sess.uid != 0 {
                ConsoleWriter::set_color(0x00FF4B4B, 0x00101418);
                println!("passwd: only root can change other users' passwords");
                ConsoleWriter::set_color(0x00D8DEE9, 0x00101418);
                return;
            }

            let graph = unsafe { &mut GRAPH };
            let db_token = match graph.lookup(0, "meta/users.db") {
                Some(t) => t,
                None => {
                    println!("passwd: /meta/users.db not found");
                    return;
                }
            };
            let db_node = &graph.nodes[db_token.target_id];
            let db_str = db_node.content_str();
            let rec = match CapGraph::find_user(db_str, target) {
                Some(r) => r,
                None => {
                    println!("passwd: user '{}' does not exist", target);
                    return;
                }
            };

            // If non-root changing own password, prompt for current password
            if sess.uid != 0 {
                print!("Current password: ");
                let mut cur_buf = [0u8; 64];
                let cur_len = match ConsoleReader::read_password(&mut cur_buf, true) {
                    Some(l) => l,
                    None => return,
                };
                if !verify_user_password(target, &cur_buf[..cur_len]) {
                    ConsoleWriter::set_color(0x00FF4B4B, 0x00101418);
                    println!("passwd: Authentication failure");
                    ConsoleWriter::set_color(0x00D8DEE9, 0x00101418);
                    return;
                }
            }

            print!("New password: ");
            let mut pw1_buf = [0u8; 64];
            let pw1_len = match ConsoleReader::read_password(&mut pw1_buf, true) {
                Some(l) => l,
                None => return,
            };
            print!("Retype password: ");
            let mut pw2_buf = [0u8; 64];
            let pw2_len = match ConsoleReader::read_password(&mut pw2_buf, true) {
                Some(l) => l,
                None => return,
            };

            if pw1_len != pw2_len || &pw1_buf[..pw1_len] != &pw2_buf[..pw2_len] {
                ConsoleWriter::set_color(0x00FF4B4B, 0x00101418);
                println!("passwd: passwords do not match");
                ConsoleWriter::set_color(0x00D8DEE9, 0x00101418);
                return;
            }

            // Rehash with user's existing salt
            let mut to_hash = [0u8; 96];
            let salt_b = rec.salt.as_bytes();
            to_hash[..salt_b.len()].copy_from_slice(salt_b);
            to_hash[salt_b.len()..salt_b.len() + pw1_len].copy_from_slice(&pw1_buf[..pw1_len]);
            let digest = sha256_digest(&to_hash[..salt_b.len() + pw1_len]);
            let mut hash_hex = [0u8; 64];
            hex_encode(&digest, &mut hash_hex);

            // Reconstruct users.db with updated line
            let mut new_db = [0u8; 1024];
            let mut d_len = 0;
            for line in db_str.lines() {
                let l = line.trim();
                if l.is_empty() { continue; }
                if l.starts_with('#') {
                    let lb = l.as_bytes();
                    new_db[d_len..d_len + lb.len()].copy_from_slice(lb); d_len += lb.len();
                    new_db[d_len] = b'\n'; d_len += 1;
                    continue;
                }
                let mut parts = l.split(':');
                let u = parts.next().unwrap_or("");
                if u == target {
                    let nb = target.as_bytes();
                    new_db[d_len..d_len + nb.len()].copy_from_slice(nb); d_len += nb.len();
                    new_db[d_len] = b':'; d_len += 1;
                    d_len += CapGraph::write_u32_dec(&mut new_db[d_len..], rec.uid);
                    new_db[d_len] = b':'; d_len += 1;
                    new_db[d_len..d_len + salt_b.len()].copy_from_slice(salt_b); d_len += salt_b.len();
                    new_db[d_len] = b':'; d_len += 1;
                    new_db[d_len..d_len + 64].copy_from_slice(&hash_hex); d_len += 64;
                    new_db[d_len] = b':'; d_len += 1;
                    let hb = rec.home.as_bytes();
                    new_db[d_len..d_len + hb.len()].copy_from_slice(hb); d_len += hb.len();
                    new_db[d_len] = b':'; d_len += 1;
                    d_len += CapGraph::write_u32_dec(&mut new_db[d_len..], rec.rights);
                    new_db[d_len] = b'\n'; d_len += 1;
                } else {
                    let lb = l.as_bytes();
                    new_db[d_len..d_len + lb.len()].copy_from_slice(lb); d_len += lb.len();
                    new_db[d_len] = b'\n'; d_len += 1;
                }
            }

            let _ = graph.write_file(0, "meta/users.db", &new_db[..d_len]);
            ConsoleWriter::set_color(0x006EBA87, 0x00101418);
            println!("passwd: password updated successfully for '{}'", target);
            ConsoleWriter::set_color(0x00D8DEE9, 0x00101418);
            return;
        },
        "logout" | "exit" => {
            let sess = unsafe { &mut CURRENT_SESSION };
            if sess.uid == 0 {
                // Exiting Genesis: rotate the rolling Exit Key and return to progen
                let next_key = rotate_genesis_exit_key();
                let key_str = core::str::from_utf8(&next_key).unwrap_or("ERROR");
                *sess = SessionState::root();
                ConsoleWriter::set_color(0x00FFD166, 0x00101418);
                println!("Genesis session closed. NEW EXIT KEY (save this!): {}", key_str);
                ConsoleWriter::set_color(0x006EBA87, 0x00101418);
                println!("Switched back to 'progen' maintainer session.");
                ConsoleWriter::set_color(0x00D8DEE9, 0x00101418);
            } else if sess.uid >= 1000 {
                *sess = SessionState::root();
                let graph = unsafe { &mut GRAPH };
                if let Some(vr) = graph.lookup(0, "vaults/progen") {
                    *current_map = vr.target_id;
                    let vr_bytes = b"vaults/progen";
                    cwd[..vr_bytes.len()].copy_from_slice(vr_bytes);
                    *cwd_len = vr_bytes.len();
                }
                ConsoleWriter::set_color(0x006EBA87, 0x00101418);
                println!("Session terminated. Switched back to 'progen'.");
                ConsoleWriter::set_color(0x00D8DEE9, 0x00101418);
            } else {
                ConsoleWriter::set_color(0x00FFD166, 0x00101418);
                println!("Progen session cannot exit. Use 'reboot' or 'poweroff'.");
                ConsoleWriter::set_color(0x00D8DEE9, 0x00101418);
            }
            return;
        },
        "pwd" => {
            if arg_str == "-h" || arg_str == "--help" {
                ConsoleWriter::set_color(0x00FFD166, 0x00101418);
                println!("Usage: pwd [options]");
                ConsoleWriter::set_color(0x00E0E0E0, 0x00101418);
                println!("Print current directory path in the capability graph.");
                println!("Options:");
                println!("  -h, --help    Show this command reference manual");
                return;
            }
            if let Ok(p) = core::str::from_utf8(&cwd[..*cwd_len]) {
                println!("{}", p);
            } else {
                println!("/");
            }
            return;
        },
        "mkdir" => {
            if arg_str.is_empty() || arg_str == "-h" || arg_str == "--help" {
                println!("Usage: mkdir <dir>");
                return;
            }
            let sess = unsafe { &CURRENT_SESSION };
            let cur_str = core::str::from_utf8(&cwd[..*cwd_len]).unwrap_or("/");
            let (res_buf, res_len) = resolve_path(cur_str, arg_str.trim(), sess.home_str());
            let res_str = core::str::from_utf8(&res_buf[..res_len]).unwrap_or("");
            if sess.uid >= 1000 && (res_str.starts_with("vaults/progen") || res_str.starts_with("meta") || res_str.starts_with("apps/sys")) {
                ConsoleWriter::set_color(0x00FF4B4B, 0x00101418);
                println!("mkdir: permission denied: /{}", res_str);
                ConsoleWriter::set_color(0x00D8DEE9, 0x00101418);
                return;
            }
            if let Err(e) = unsafe { GRAPH.mkdir_path(0, res_str, RIGHTS_ALL) } {
                ConsoleWriter::set_color(0x00FF4B4B, 0x00101418);
                println!("mkdir: {}: {}", arg_str, e);
                ConsoleWriter::set_color(0x00D8DEE9, 0x00101418);
            }
            return;
        },
        "touch" => {
            if arg_str.is_empty() || arg_str == "-h" || arg_str == "--help" {
                println!("Usage: touch <file>");
                return;
            }
            let sess = unsafe { &CURRENT_SESSION };
            let cur_str = core::str::from_utf8(&cwd[..*cwd_len]).unwrap_or("/");
            let (res_buf, res_len) = resolve_path(cur_str, arg_str.trim(), sess.home_str());
            let res_str = core::str::from_utf8(&res_buf[..res_len]).unwrap_or("");
            if sess.uid >= 1000 && (res_str.starts_with("vaults/progen") || res_str.starts_with("meta") || res_str.starts_with("apps/sys")) {
                ConsoleWriter::set_color(0x00FF4B4B, 0x00101418);
                println!("touch: permission denied: /{}", res_str);
                ConsoleWriter::set_color(0x00D8DEE9, 0x00101418);
                return;
            }
            if unsafe { GRAPH.lookup(0, res_str) }.is_none() {
                if let Err(e) = unsafe { GRAPH.write_file(0, res_str, b"") } {
                    ConsoleWriter::set_color(0x00FF4B4B, 0x00101418);
                    println!("touch: {}: {}", arg_str, e);
                    ConsoleWriter::set_color(0x00D8DEE9, 0x00101418);
                }
            }
            return;
        },
        "rm" => {
            if arg_str.is_empty() || arg_str == "-h" || arg_str == "--help" {
                println!("Usage: rm <path>");
                return;
            }
            let sess = unsafe { &CURRENT_SESSION };
            let cur_str = core::str::from_utf8(&cwd[..*cwd_len]).unwrap_or("/");
            let (res_buf, res_len) = resolve_path(cur_str, arg_str.trim(), sess.home_str());
            let res_str = core::str::from_utf8(&res_buf[..res_len]).unwrap_or("");
            if res_str == "meta" || res_str.starts_with("meta/") || res_str == "apps/sys" || res_str.starts_with("apps/sys/") {
                if sess.uid != 0 {
                    ConsoleWriter::set_color(0x00FF4B4B, 0x00101418);
                    println!("rm: permission denied: /{} is protected (genesis required)", res_str);
                    ConsoleWriter::set_color(0x00D8DEE9, 0x00101418);
                    return;
                }
            }
            if sess.uid >= 1000 && res_str.starts_with("vaults/progen") {
                ConsoleWriter::set_color(0x00FF4B4B, 0x00101418);
                println!("rm: permission denied: /{}", res_str);
                ConsoleWriter::set_color(0x00D8DEE9, 0x00101418);
                return;
            }
            if let Err(e) = unsafe { GRAPH.remove_path(0, res_str) } {
                ConsoleWriter::set_color(0x00FF4B4B, 0x00101418);
                println!("rm: {}: {}", arg_str, e);
                ConsoleWriter::set_color(0x00D8DEE9, 0x00101418);
            }
            return;
        },
        "cp" | "mv" => {
            let mut parts = arg_str.split_whitespace();
            let src_arg = parts.next().unwrap_or("");
            let dst_arg = parts.next().unwrap_or("");
            if src_arg.is_empty() || dst_arg.is_empty() {
                println!("Usage: {} <src> <dst>", cmd);
                return;
            }
            let sess = unsafe { &CURRENT_SESSION };
            let cur_str = core::str::from_utf8(&cwd[..*cwd_len]).unwrap_or("/");
            let (sbuf, slen) = resolve_path(cur_str, src_arg, sess.home_str());
            let (dbuf, dlen) = resolve_path(cur_str, dst_arg, sess.home_str());
            let s_str = core::str::from_utf8(&sbuf[..slen]).unwrap_or("");
            let d_str = core::str::from_utf8(&dbuf[..dlen]).unwrap_or("");
            if sess.uid >= 1000 && (s_str.starts_with("vaults/progen") || d_str.starts_with("vaults/progen") || d_str.starts_with("meta") || d_str.starts_with("apps/sys") || s_str == "meta/users.db" || s_str == "meta/genesis.seal") {
                ConsoleWriter::set_color(0x00FF4B4B, 0x00101418);
                println!("{}: permission denied", cmd);
                ConsoleWriter::set_color(0x00D8DEE9, 0x00101418);
                return;
            }
            let res = if cmd == "cp" {
                unsafe { GRAPH.copy_file(0, s_str, d_str) }
            } else {
                unsafe { GRAPH.move_file(0, s_str, d_str) }
            };
            if let Err(e) = res {
                ConsoleWriter::set_color(0x00FF4B4B, 0x00101418);
                println!("{}: {}", cmd, e);
                ConsoleWriter::set_color(0x00D8DEE9, 0x00101418);
            }
            return;
        },
        "clear" => {
            if arg_str == "-h" || arg_str == "--help" {
                ConsoleWriter::set_color(0x00FFD166, 0x00101418);
                println!("Usage: clear [options]");
                ConsoleWriter::set_color(0x00E0E0E0, 0x00101418);
                println!("Clear console canvas and redraw system status banner.");
                println!("Options:");
                println!("  -h, --help    Show this command reference manual");
                return;
            }
            ConsoleWriter::draw_banner();
            println!();
            return;
        },
        "reboot" => {
            if arg_str == "-h" || arg_str == "--help" {
                ConsoleWriter::set_color(0x00FFD166, 0x00101418);
                println!("Usage: reboot [options]");
                ConsoleWriter::set_color(0x00E0E0E0, 0x00101418);
                println!("Trigger hardware system reboot of the AxiomOS substrate.");
                println!("Options:");
                println!("  -h, --help    Show this command reference manual");
                return;
            }
            ConsoleWriter::set_color(0x00FFD166, 0x00101418); // Gold Yellow
            println!("Rebooting AxiomOS substrate...");
            unsafe {
                libaxiom::syscall::invoke_short(0x100000005, libaxiom::syscall::OP_SYS_REBOOT, 0, 0);
            }
            return;
        },
        "shutdown" | "poweroff" => {
            if arg_str == "-h" || arg_str == "--help" {
                ConsoleWriter::set_color(0x00FFD166, 0x00101418);
                println!("Usage: shutdown [options] (or poweroff)");
                ConsoleWriter::set_color(0x00E0E0E0, 0x00101418);
                println!("Cleanly power down machine substrate or hypervisor via ACPI.");
                println!("Options:");
                println!("  -h, --help    Show this command reference manual");
                return;
            }
            ConsoleWriter::set_color(0x00FFD166, 0x00101418); // Gold Yellow
            println!("Powering down AxiomOS substrate...");
            unsafe {
                libaxiom::syscall::invoke_short(0x100000005, libaxiom::syscall::OP_SYS_SHUTDOWN, 0, 0);
            }
            return;
        },
        "kpanic" | "panic" => {
            let scenario = match arg_str {
                "gpf" | "1" => 1u64,
                "pagefault" | "pf" | "2" => 2u64,
                "doublefault" | "df" | "3" => 3u64,
                "divzero" | "div0" | "4" => 4u64,
                "help" | "-h" | "--help" => {
                    ConsoleWriter::set_color(0x00FFD166, 0x00101418);
                    println!("Usage: kpanic [scenario] [options]");
                    ConsoleWriter::set_color(0x00E0E0E0, 0x00101418);
                    println!("Trigger test hardware exception vectors and diagnostic panic screen.");
                    println!("Scenarios:");
                    println!("  assert        - Kernel Rust assertion failure panic!() [default]");
                    println!("  gpf           - General Protection Fault (#13) test");
                    println!("  pagefault     - Kernel Page Fault (#14) unmapped dereference");
                    println!("  doublefault   - Double Fault (#8) exception test");
                    println!("  divzero       - Divide by Zero (#0) hardware trap test");
                    println!("Options:");
                    println!("  -h, --help    Show this command reference manual");
                    return;
                },
                _ => 0u64, // Default: assert
            };

            ConsoleWriter::set_color(0x00FF4B4B, 0x00101418); // Crimson Red
            println!("[TRIGGER] Invoking Kernel Panic Diagnostic Scenario: {}...", if arg_str.is_empty() { "assert" } else { arg_str });
            unsafe {
                libaxiom::syscall::invoke_short(0x100000005, libaxiom::syscall::OP_KERNEL_PANIC, scenario, 0);
            }
            return;
        },
        _ => {},
    }

    let _ = dispatch_binary(cmd, arg_str, current_map, cwd, cwd_len, is_curr, is_background, 0, 0);
}

fn dispatch_binary(
    cmd: &str,
    arg_str: &str,
    current_map: &mut usize,
    cwd: &mut [u8; 64],
    cwd_len: &mut usize,
    is_curr: bool,
    is_background: bool,
    custom_console_cap: u64,
    custom_stdin_cap: u64,
) -> Result<u32, &'static str> {
    // 4. Resolve binary in bin/ or via path
    let graph = unsafe { &mut GRAPH };

    // Check for redirection in argument (e.g. echo hello > test.txt)
    let (exec_args, redirect_file) = if let Some(arrow_idx) = arg_str.find('>') {
        let text_part = arg_str[..arrow_idx].trim();
        let file_part = arg_str[arrow_idx + 1..].trim();
        (text_part, Some(file_part))
    } else {
        (arg_str, None)
    };

    // If redirected with echo, write file directly and do not echo to screen
    if let Some(fname) = redirect_file {
        if !fname.is_empty() {
            let mut file_data = [0u8; 512];
            let raw_text = exec_args.trim_matches('"').trim_matches('\'');
            let tb = raw_text.as_bytes();
            let flen = core::cmp::min(tb.len(), 510);
            file_data[..flen].copy_from_slice(&tb[..flen]);
            file_data[flen] = b'\n';

            let cur_str = core::str::from_utf8(&cwd[..*cwd_len]).unwrap_or("/");
            let sess = unsafe { &CURRENT_SESSION };
            let (res_buf, res_len) = resolve_path(cur_str, fname, sess.home_str());
            if let Ok(res_str) = core::str::from_utf8(&res_buf[..res_len]) {
                if sess.uid != 0 && (res_str == "vaults/root" || res_str.starts_with("vaults/root/") || res_str == "meta" || res_str.starts_with("meta/")) {
                    ConsoleWriter::set_color(0x00FF4B4B, 0x00101418);
                    println!("echo: permission denied: insufficient capability rights");
                    ConsoleWriter::set_color(0x00D8DEE9, 0x00101418);
                    return Ok(0);
                }
                if let Err(e) = graph.write_file(0, res_str, &file_data[..flen + 1]) {
                    ConsoleWriter::set_color(0x00FF4B4B, 0x00101418);
                    println!("echo: {}: {}", fname, e);
                }
            }
            return Ok(0);
        }
    }

    // Determine target map for directory listings
    let cur_str = core::str::from_utf8(&cwd[..*cwd_len]).unwrap_or("/");
    let mut ls_path: Option<&str> = None;
    let mut is_help_flag = false;

    for token in exec_args.split_whitespace() {
        if token == "-h" || token == "--help" || token == "-dh" {
            is_help_flag = true;
        } else if !token.starts_with('-') {
            ls_path = Some(token);
        }
    }

    let target_map_id = if cmd == "ls" && !is_help_flag {
        if let Some(path_arg) = ls_path {
            let sess = unsafe { &CURRENT_SESSION };
            let (res_buf, res_len) = resolve_path(cur_str, path_arg, sess.home_str());
            let res_str = core::str::from_utf8(&res_buf[..res_len]).unwrap_or("/");
            if sess.uid != 0 && (res_str == "vaults/root" || res_str.starts_with("vaults/root/")) {
                ConsoleWriter::set_color(0x00FF4B4B, 0x00101418);
                println!("ls: cannot access '{}': Permission denied", path_arg);
                ConsoleWriter::set_color(0x00D8DEE9, 0x00101418);
                return Err("Permission denied");
            }
            if res_str == "/" {
                0
            } else if let Some(token) = graph.lookup(0, res_str) {
                if graph.nodes[token.target_id].kind == GraphObjectKind::DirectoryMap {
                    token.target_id
                } else {
                    println!("ls: cannot access '{}': Not a directory", path_arg);
                    return Err("Not a directory");
                }
            } else {
                println!("ls: cannot access '{}': No such file or directory", path_arg);
                return Err("No such file or directory");
            }
        } else {
            *current_map
        }
    } else {
        *current_map
    };

    // Populate MAP_CTX so ls.bin can read entries
    unsafe {
        let map_node = &graph.nodes[target_map_id];
        let mut count = 0;
        for link in map_node.entries.iter() {
            if link.in_use && count < 16 {
                let ent = &mut MAP_CTX.entries[count];
                ent.name = link.name;
                let target = &graph.nodes[link.token.target_id];
                ent.is_dir = if target.kind == GraphObjectKind::DirectoryMap { 
                    1 
                } else if target.kind == GraphObjectKind::DeviceEndpoint { 
                    2 
                } else { 
                    0 
                };
                ent.data_len = target.data_len as u32;
                ent.rights = link.token.rights;
                ent.in_use = 1;
                ent._pad = [0; 6];
                ent.data = target.data_ptr;
                count += 1;
            }
        }
        MAP_CTX.count = count as u32;
    }

    // Try looking up:
    // - If cmd contains '/': resolve via explicit path (./local or /apps/sys/...)
    // - If cmd is a bare word: search ONLY apps/sys/<cmd>.bin and apps/sys/<cmd>
    let mut target_token = None;

    if cmd.contains('/') {
        if cmd.starts_with("./") {
            let local_cmd = &cmd[2..];
            target_token = graph.lookup(*current_map, local_cmd);
            if target_token.is_none() {
                let mut bin_path: [u8; 64] = [0; 64];
                let cmd_bytes = local_cmd.as_bytes();
                let clen = core::cmp::min(cmd_bytes.len(), 50);
                bin_path[..clen].copy_from_slice(&cmd_bytes[..clen]);
                bin_path[clen..clen + 4].copy_from_slice(b".bin");
                if let Ok(bp_str) = core::str::from_utf8(&bin_path[..clen + 4]) {
                    target_token = graph.lookup(*current_map, bp_str);
                }
            }
        } else {
            let clean_cmd = cmd.trim_matches('/');
            target_token = graph.lookup(0, clean_cmd);
            if target_token.is_none() {
                let mut bin_path: [u8; 64] = [0; 64];
                let cmd_bytes = clean_cmd.as_bytes();
                let clen = core::cmp::min(cmd_bytes.len(), 50);
                bin_path[..clen].copy_from_slice(&cmd_bytes[..clen]);
                bin_path[clen..clen + 4].copy_from_slice(b".bin");
                if let Ok(bp_str) = core::str::from_utf8(&bin_path[..clen + 4]) {
                    target_token = graph.lookup(0, bp_str);
                }
            }
        }
    } else {
        // Bare command: search system binary catalog (apps/sys/<cmd>.bin and apps/sys/<cmd>)
        let mut bin_path: [u8; 64] = [0; 64];
        let pfx = b"apps/sys/";
        bin_path[..pfx.len()].copy_from_slice(pfx);
        let cmd_bytes = cmd.as_bytes();
        let clen = core::cmp::min(cmd_bytes.len(), 45);
        bin_path[pfx.len()..pfx.len() + clen].copy_from_slice(&cmd_bytes[..clen]);
        let ext = b".bin";
        bin_path[pfx.len() + clen..pfx.len() + clen + ext.len()].copy_from_slice(ext);
        let total = pfx.len() + clen + ext.len();
        if let Ok(bp_str) = core::str::from_utf8(&bin_path[..total]) {
            target_token = graph.lookup(0, bp_str);
        }

        if target_token.is_none() {
            let mut bin_path2: [u8; 64] = [0; 64];
            bin_path2[..pfx.len()].copy_from_slice(pfx);
            bin_path2[pfx.len()..pfx.len() + clen].copy_from_slice(&cmd_bytes[..clen]);
            let total2 = pfx.len() + clen;
            if let Ok(bp_str) = core::str::from_utf8(&bin_path2[..total2]) {
                target_token = graph.lookup(0, bp_str);
            }
        }

        // Fallback: search user-installed capability packages (/apps/pkg/<cmd>.bin and /apps/pkg/<cmd>)
        if target_token.is_none() {
            let pkg_pfx = b"apps/pkg/";
            let mut pkg_path: [u8; 64] = [0; 64];
            pkg_path[..pkg_pfx.len()].copy_from_slice(pkg_pfx);
            pkg_path[pkg_pfx.len()..pkg_pfx.len() + clen].copy_from_slice(&cmd_bytes[..clen]);
            pkg_path[pkg_pfx.len() + clen..pkg_pfx.len() + clen + ext.len()].copy_from_slice(ext);
            let pkg_total = pkg_pfx.len() + clen + ext.len();
            if let Ok(bp_str) = core::str::from_utf8(&pkg_path[..pkg_total]) {
                target_token = graph.lookup(0, bp_str);
            }
            if target_token.is_none() {
                let pkg_total2 = pkg_pfx.len() + clen;
                if let Ok(bp_str) = core::str::from_utf8(&pkg_path[..pkg_total2]) {
                    target_token = graph.lookup(0, bp_str);
                }
            }
        }
    }

    let token = match target_token {
        Some(t) => t,
        None => {
            ConsoleWriter::set_color(0x00FF4B4B, 0x00101418); // Crimson Red
            print!("axiom: command not found: ");
            ConsoleWriter::set_color(0x00E0E0E0, 0x00101418);
            println!("{}", cmd);
            println!("Type 'help' for available commands.");
            return Err("Command not found");
        }
    };

    let target_node = &graph.nodes[token.target_id];
    if target_node.kind == GraphObjectKind::DirectoryMap {
        println!("axiom: {}: Is a directory", cmd);
        return Err("Is a directory");
    }
    if target_node.kind == GraphObjectKind::DeviceEndpoint {
        println!("axiom: {}: Cannot execute capability endpoint", cmd);
        return Err("Cannot execute endpoint");
    }
    if target_node.kind != GraphObjectKind::Blob {
        println!("axiom: {}: Not an executable binary", cmd);
        return Err("Not an executable binary");
    }

    // Security & Execution Guard:
    // 1. Check capability rights: must possess RIGHTS_EXEC
    if (token.rights & libaxiom::fs::RIGHTS_EXEC) == 0 {
        ConsoleWriter::set_color(0x00FF4B4B, 0x00101418);
        println!("axiom: {}: Permission denied (not executable)", cmd);
        return Err("Permission denied");
    }

    // 2. Reject common non-executable document file extensions
    let non_exec_exts = [".txt", ".md", ".sys", ".ledger", ".log", ".csv", ".json"];
    for ext in non_exec_exts {
        if cmd.ends_with(ext) {
            ConsoleWriter::set_color(0x00FF4B4B, 0x00101418);
            println!("axiom: cannot execute '{}': Exec format error", cmd);
            return Err("Exec format error");
        }
    }

    // 5. Prepare CapKeyring
    let mut username_buf = [0u8; 32];
    username_buf[..4].copy_from_slice(b"root");

    // If command is `cat`, `axe`, `grep`, `sh`, or `crun` (with file operand), resolve target file blob into BLOB_CTX
    let is_file_cmd = cmd == "cat" || cmd == "axe" || cmd == "sh" || cmd == "crun" ||
                      (cmd == "grep" && !exec_args.is_empty() && exec_args.split_whitespace().count() >= 2);
    let storage_cap_val = if is_file_cmd && !exec_args.is_empty() && exec_args != "-dh" && exec_args != "-h" && exec_args != "--help" {
        unsafe {
            BLOB_CTX.length = 0;
            BLOB_CTX.modified = 0;

            let mut file_arg: Option<&str> = None;
            let mut arg_idx = 0;
            for token in exec_args.split_whitespace() {
                if !token.starts_with('-') {
                    if cmd == "grep" {
                        if arg_idx == 1 {
                            file_arg = Some(token);
                            break;
                        }
                    } else {
                        file_arg = Some(token);
                        break;
                    }
                    arg_idx += 1;
                }
            }

            if let Some(fpath) = file_arg {
                let cur_str = core::str::from_utf8(&cwd[..*cwd_len]).unwrap_or("/");
                let sess = &CURRENT_SESSION;
                let (res_buf, res_len) = resolve_path(cur_str, fpath, sess.home_str());
                let res_str = core::str::from_utf8(&res_buf[..res_len]).unwrap_or("");

                if sess.uid != 0 && (res_str == "vaults/root" || res_str.starts_with("vaults/root/") || res_str == "meta/users.db") {
                    ConsoleWriter::set_color(0x00FF4B4B, 0x00101418);
                    println!("{}: permission denied: insufficient capability rights for /{}", cmd, res_str);
                    ConsoleWriter::set_color(0x00D8DEE9, 0x00101418);
                    return Err("Permission denied");
                }
                if sess.uid != 0 && cmd == "axe" && (res_str == "meta" || res_str.starts_with("meta/")) {
                    ConsoleWriter::set_color(0x00FF4B4B, 0x00101418);
                    println!("axe: permission denied: cannot modify /meta ledger");
                    ConsoleWriter::set_color(0x00D8DEE9, 0x00101418);
                    return Err("Permission denied");
                }

                if let Some(target_token) = graph.lookup(0, res_str) {
                    let target = &graph.nodes[target_token.target_id];
                    if target.kind == GraphObjectKind::Blob && target.data_len > 0 {
                        let clen = core::cmp::min(target.data_len, 1024);
                        core::ptr::copy_nonoverlapping(target.data_ptr, BLOB_CTX.data.as_mut_ptr(), clen);
                        BLOB_CTX.length = clen as u32;
                    } else if target.kind == GraphObjectKind::DeviceEndpoint {
                        if cmd == "axe" {
                            println!("axe: cannot edit capability endpoint '{}'", fpath);
                            return Err("Cannot edit endpoint");
                        }
                        if target.data_len > 0 && !target.data_ptr.is_null() {
                            let clen = core::cmp::min(target.data_len, 1024);
                            core::ptr::copy_nonoverlapping(target.data_ptr, BLOB_CTX.data.as_mut_ptr(), clen);
                            BLOB_CTX.length = clen as u32;
                        } else {
                            let slot = target.data_len;
                            let desc: &[u8] = if res_str.ends_with("ata0p1") {
                                b"[CAPABILITY ENDPOINT: System Substrate Partition Slice (ata0p1)]\nRange: LBA 2048..10239 (4 MB, Read-Only)\nOperations: OP_STORAGE_READ(20)\n"
                            } else if res_str.ends_with("ata0p2") {
                                b"[CAPABILITY ENDPOINT: Continual VaultStore Partition Slice (ata0p2)]\nRange: LBA 10240..32734 (11.5 MB, Read/Write)\nOperations: OP_STORAGE_READ(20), OP_STORAGE_WRITE(21)\nFormat: Sovereign CapObjects (CoW Generation Monotonic Extents)\n"
                            } else {
                                match slot {
                                    5 => b"[CAPABILITY ENDPOINT: Console Video & Framebuffer Subsystem (Slot 5)]\nOperations: OP_CONSOLE_WRITE(6), CLEAR(7), BANNER(8), COLOR(9), GETCHAR(10), SET_CURSOR(11)\nChannels: Framebuffer (1280x720 32bpp) & PS/2 Keyboard Input\n",
                                    7 => b"[CAPABILITY ENDPOINT: Primary ATA PIO Storage Controller (Slot 7 / ata0)]\nOperations: OP_STORAGE_READ(20), OP_STORAGE_WRITE(21)\nChannels: IDE Port 0x1F0..0x1F7 (512-byte raw sectors)\nPartition Scheme: UEFI GPT (Protective MBR)\n",
                                    _ => b"[CAPABILITY ENDPOINT: Hardware Device Interface]\n",
                                }
                            };
                            let dlen = desc.len();
                            BLOB_CTX.data[..dlen].copy_from_slice(desc);
                            BLOB_CTX.length = dlen as u32;
                        }
                    } else if target.kind == GraphObjectKind::DirectoryMap {
                        if cmd == "axe" {
                            println!("axe: cannot edit directory map '{}'", fpath);
                            return Err("Cannot edit directory map");
                        }
                        let msg = b"cat: Is a capability directory map (use 'ls' to view entries)\n";
                        BLOB_CTX.data[..msg.len()].copy_from_slice(msg);
                        BLOB_CTX.length = msg.len() as u32;
                    }
                }
            }
            &raw mut BLOB_CTX as u64
        }
    } else {
        &raw const MAP_CTX as u64
    };

    let console_cap_val = if custom_console_cap != 0 { custom_console_cap } else { 0x100000005 };
    let stdin_cap_val = if custom_stdin_cap != 0 { custom_stdin_cap } else { 0x100000006 };

    let sess = unsafe { &CURRENT_SESSION };
    let keyring = CapKeyring {
        user_id: sess.uid,
        rights: if is_curr { sess.rights } else { 0b0011 & sess.rights },
        storage_cap: storage_cap_val,
        console_cap: console_cap_val,
        user_name: sess.name,
        stdin_cap: stdin_cap_val,
    };

    // 6. Prepare argc and argv in memory
    let mut arg0_buf = [0u8; 32];
    let cmd_b = cmd.as_bytes();
    arg0_buf[..cmd_b.len()].copy_from_slice(cmd_b);

    let mut arg_bufs: [[u8; 64]; 8] = [[0u8; 64]; 8];
    let mut argv_ptrs: [*const u8; 9] = [core::ptr::null(); 9];
    argv_ptrs[0] = arg0_buf.as_ptr();
    let mut argc = 1;

    let bytes = exec_args.as_bytes();
    let mut i = 0;
    while i < bytes.len() && argc < 8 {
        while i < bytes.len() && (bytes[i] == b' ' || bytes[i] == b'\t') {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }

        let start = i;
        if bytes[i] == b'"' || bytes[i] == b'\'' {
            let q = bytes[i];
            i += 1;
            while i < bytes.len() && bytes[i] != q {
                i += 1;
            }
            if i < bytes.len() {
                i += 1;
            }
        } else {
            while i < bytes.len() && bytes[i] != b' ' && bytes[i] != b'\t' {
                i += 1;
            }
        }

        let token_slice = &bytes[start..i];
        let tlen = core::cmp::min(token_slice.len(), 63);
        arg_bufs[argc - 1][..tlen].copy_from_slice(&token_slice[..tlen]);
        arg_bufs[argc - 1][tlen] = 0;
        argv_ptrs[argc] = arg_bufs[argc - 1].as_ptr();
        argc += 1;
    }

    // 7. Spawn isolated Ring 3 process via OP_TASK_SPAWN
    let is_map = storage_cap_val == &raw const MAP_CTX as u64;
    let is_blob = storage_cap_val == &raw mut BLOB_CTX as u64;

    let mut spawn_params = TaskSpawnParams {
        binary_ptr: target_node.data_ptr as u64,
        binary_len: target_node.data_len as u64,
        user_id: keyring.user_id,
        rights: keyring.rights,
        storage_cap: keyring.storage_cap,
        console_cap: keyring.console_cap,
        user_name: keyring.user_name,
        map_ctx_ptr: if is_map { &raw const MAP_CTX as u64 } else { 0 },
        blob_ctx_ptr: if is_blob { &raw mut BLOB_CTX as u64 } else { 0 },
        argc: argc as u64,
        argv_ptrs: [0; 8],
        stdin_cap: keyring.stdin_cap,
    };
    for a in 0..core::cmp::min(argc, 8) {
        spawn_params.argv_ptrs[a] = argv_ptrs[a] as u64;
    }

    match unsafe { task_spawn(&spawn_params) } {
        Ok(child_pid) => {
            if custom_console_cap != 0 || custom_stdin_cap != 0 {
                return Ok(child_pid);
            }

            if is_background {
                unsafe {
                    for slot in BG_PIDS.iter_mut() {
                        if *slot == 0 {
                            *slot = child_pid;
                            break;
                        }
                    }
                }
                ConsoleWriter::set_color(0x006EBA87, 0x00101418); // Sage Emerald
                println!("[Spawned background process PID {}]", child_pid);
                ConsoleWriter::set_color(0x00D8DEE9, 0x00101418);
                return Ok(child_pid);
            }

            // Wait for child process to finish, retrieving written-back blob data if editing
            let wait_res = unsafe {
                task_wait(
                    child_pid,
                    if is_blob { &raw mut BLOB_CTX as *mut u8 } else { core::ptr::null_mut() },
                )
            };
            match wait_res {
                Ok(exit_code) => {
                    if exit_code != 0 {
                        ConsoleWriter::set_color(0x00E05555, 0x00101418); // Muted Crimson
                        if exit_code == 139 {
                            println!("[Process PID {} crashed: Segmentation Fault (#14)]", child_pid);
                        } else if exit_code == 136 {
                            println!("[Process PID {} crashed: Floating Point Exception / Divide by Zero (#0)]", child_pid);
                        } else if exit_code == 132 {
                            println!("[Process PID {} crashed: Illegal Instruction (#6)]", child_pid);
                        } else if exit_code == 130 {
                            println!("^C");
                        } else {
                            println!("[Process PID {} exited with code {}]", child_pid, exit_code);
                        }
                        ConsoleWriter::set_color(0x00D8DEE9, 0x00101418); // Silver
                    }
                },
                Err(err) => {
                    ConsoleWriter::set_color(0x00E05555, 0x00101418);
                    println!("[Failed to wait for child PID {}: {:?}]", child_pid, err);
                    ConsoleWriter::set_color(0x00D8DEE9, 0x00101418);
                }
            }

            // 9. If axe modified the buffer, flush writeback to CapGraph
            if cmd == "axe" && !exec_args.is_empty() && exec_args != "-dh" {
                unsafe {
                    if BLOB_CTX.modified != 0 {
                        let len = core::cmp::min(BLOB_CTX.length as usize, 1024);
                        let cur_str = core::str::from_utf8(&cwd[..*cwd_len]).unwrap_or("/");
                        let sess = &CURRENT_SESSION;
                        let (res_buf, res_len) = resolve_path(cur_str, exec_args.trim(), sess.home_str());
                        if let Ok(res_str) = core::str::from_utf8(&res_buf[..res_len]) {
                            let _ = graph.write_file(0, res_str, &BLOB_CTX.data[..len]);
                        }
                    }
                }
            }

            Ok(child_pid)
        },
        Err(err) => {
            ConsoleWriter::set_color(0x00E05555, 0x00101418);
            println!("axiom: failed to spawn task '{}': {:?}", cmd, err);
            ConsoleWriter::set_color(0x00D8DEE9, 0x00101418);
            Err("Failed to spawn task")
        }
    }
}
