// proc_bridge.rs — Shared plumbing for newline-delimited JSON-over-named-pipe
// runtime bridges (import[cs-proc], import[js-proc]).
//
// Each language bridge spawns a host process that:
//   1. creates a named-pipe server named as passed on the command line (Linux / macOS: a Unix domain socket at that
//      path; Node.js and .NET's NamedPipeServerStream take the path as it is; full_compile_plan.md 7-7),
//   2. prints "READY\n" on stdout once the server is listening,
// then this side connects to the pipe as a synchronous duplex client and
// exchanges one JSON object per line.
//
// The per-language differences (spawn arguments, request ops, value encoding)
// stay in the caller; only the pipe mechanics live here.

use std::io::{BufRead, BufReader, BufWriter, Write};
use std::sync::atomic::{AtomicU64, Ordering};

// ── Pipe name generator ──────────────────────────────────────────────────────

static PIPE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Generate a process-unique pipe name of the form `\\.\pipe\arrow_<prefix>_<pid>_<n>`.
#[cfg(windows)]
pub fn new_pipe_name(prefix: &str) -> Result<String, String> {
    let n = PIPE_COUNTER.fetch_add(1, Ordering::Relaxed);
    Ok(format!(r"\\.\pipe\arrow_{prefix}_{}_{n}", std::process::id()))
}

/// The path of the socket, in a new directory that only this user can enter: `<temp>/arrow_<prefix>_<pid>_<n>/s`.
/// [`open_pipe_client`] removes both as soon as it is connected.
#[cfg(unix)]
pub fn new_pipe_name(prefix: &str) -> Result<String, String> {
    use std::os::unix::fs::DirBuilderExt;
    let n = PIPE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("arrow_{prefix}_{}_{n}", std::process::id()));
    // Left behind by an earlier process with the same id (it can only be removed when it is ours).
    let _ = std::fs::remove_dir_all(&dir);
    let failed = |e: std::io::Error| format!("{prefix}-proc: cannot make '{}': {e}", dir.display());
    std::fs::DirBuilder::new().mode(0o700).create(&dir).map_err(failed)?;
    dir.join("s").into_os_string().into_string().map_err(|p| format!("{prefix}-proc: the path of the temporary directory is not UTF-8: {p:?}"))
}

/// The connected end of the pipe.
#[cfg(windows)]
type Pipe = std::fs::File;
#[cfg(unix)]
type Pipe = std::os::unix::net::UnixStream;

// ── PipeConn ─────────────────────────────────────────────────────────────────

/// A live connection to a spawned host process over a named pipe.
/// Owns the child so it stays alive; `Drop` sends a best-effort `quit`.
pub struct PipeConn {
    // Keep the child alive; dropped (after quit) when the connection is dropped.
    _child: std::process::Child,
    reader: BufReader<Pipe>,
    writer: BufWriter<Pipe>,
    next_id: u64,
}

impl PipeConn {
    /// Complete the handshake with an already-spawned `child` (whose stdout must
    /// be piped): read its "READY" line, then connect to `pipe_name` as a client.
    /// `tag` only prefixes error messages (e.g. "cs-proc" / "js-proc").
    pub fn connect(
        mut child: std::process::Child,
        pipe_name: &str,
        tag: &str,
    ) -> Result<Self, String> {
        // Read "READY" from the child's stdout (signals the pipe server is up).
        {
            let stdout = child
                .stdout
                .take()
                .ok_or_else(|| format!("{tag}: no stdout from host process"))?;
            let mut line = String::new();
            BufReader::new(stdout)
                .read_line(&mut line)
                .map_err(|e| format!("{tag}: reading READY: {e}"))?;
            if line.trim() != "READY" {
                return Err(format!(
                    "{tag}: unexpected startup message: {:?}",
                    line.trim()
                ));
            }
        }

        // Open the named pipe as a synchronous duplex client.
        let file = open_pipe_client(pipe_name, tag)?;
        let reader = BufReader::new(
            file.try_clone()
                .map_err(|e| format!("{tag}: clone file handle: {e}"))?,
        );
        let writer = BufWriter::new(file);

        Ok(PipeConn {
            _child: child,
            reader,
            writer,
            next_id: 1,
        })
    }

    /// Send one JSON request (an `id` field is injected) and read one JSON
    /// response line. Returns the `ok` value, or an error if the response
    /// carries an `err`.
    pub fn send_recv(
        &mut self,
        mut req: serde_json::Value,
        tag: &str,
    ) -> Result<serde_json::Value, String> {
        let id = self.next_id;
        self.next_id += 1;
        req["id"] = serde_json::json!(id);

        let line = serde_json::to_string(&req).map_err(|e| format!("{tag}: encode: {e}"))?;
        self.writer
            .write_all(line.as_bytes())
            .and_then(|_| self.writer.write_all(b"\n"))
            .and_then(|_| self.writer.flush())
            .map_err(|e| format!("{tag}: write: {e}"))?;

        let mut resp = String::new();
        self.reader
            .read_line(&mut resp)
            .map_err(|e| format!("{tag}: read: {e}"))?;

        let v: serde_json::Value = serde_json::from_str(resp.trim())
            .map_err(|e| format!("{tag}: bad JSON response: {e}\nraw: {resp}"))?;

        if let Some(err) = v.get("err").and_then(|e| e.as_str()) {
            // 相手（C# のホスト・Node.js のブリッジ）が要求を処理する中で起きたエラー（投げられた例外）は `ForeignError`
            // （7-4。以前は `{tag} remote: …` のままで、`except` で捕まえられなかった）。⚠ 相手は Arrow の種類つきの
            // エラーを作らないので、`TypeError: …` で始まっても（JS の TypeError）それは相手の言語の例外
            return Err(format!("ForeignError: {err}"));
        }

        Ok(v["ok"].clone())
    }
}

impl Drop for PipeConn {
    fn drop(&mut self) {
        // Best-effort shutdown; ignore errors.
        let _ = self.send_recv(serde_json::json!({"op": "quit"}), "proc");
    }
}

// ── Named-pipe client open ───────────────────────────────────────────────────

/// Open a Windows named pipe as a synchronous duplex client.
/// Retries to handle the race between host startup and connect.
#[cfg(windows)]
fn open_pipe_client(pipe_name: &str, tag: &str) -> Result<Pipe, String> {
    use std::os::windows::io::FromRawHandle;

    let wide: Vec<u16> = {
        use std::os::windows::ffi::OsStrExt;
        std::ffi::OsStr::new(pipe_name)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    };

    const GENERIC_READ: u32 = 0x80000000;
    const GENERIC_WRITE: u32 = 0x40000000;
    const OPEN_EXISTING: u32 = 3;

    extern "system" {
        fn CreateFileW(
            lpFileName: *const u16,
            dwDesiredAccess: u32,
            dwShareMode: u32,
            lpSecurityAttributes: *const u8,
            dwCreationDisposition: u32,
            dwFlagsAndAttributes: u32,
            hTemplateFile: *mut std::ffi::c_void,
        ) -> *mut std::ffi::c_void;
        fn WaitNamedPipeW(lpNamedPipeName: *const u16, nTimeOut: u32) -> i32;
        fn GetLastError() -> u32;
    }

    for attempt in 0..20u32 {
        let handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                std::ptr::null(),
                OPEN_EXISTING,
                0,
                std::ptr::null_mut(),
            )
        };

        if (handle as isize) != -1 {
            return Ok(unsafe { std::fs::File::from_raw_handle(handle as _) });
        }

        let err = unsafe { GetLastError() };
        const ERROR_PIPE_BUSY: u32 = 231;
        if err == ERROR_PIPE_BUSY {
            unsafe { WaitNamedPipeW(wide.as_ptr(), 5000) };
        } else if attempt < 8 {
            // Pipe may not exist yet — brief pause and retry.
            std::thread::sleep(std::time::Duration::from_millis(150));
        } else {
            return Err(format!(
                "{tag}: CreateFileW failed with error {err} on pipe '{pipe_name}'"
            ));
        }
    }

    Err(format!(
        "{tag}: timeout connecting to named pipe '{pipe_name}'"
    ))
}

/// Connect to the socket. The host listens before it prints READY, so there is nothing to wait for.
#[cfg(unix)]
fn open_pipe_client(pipe_name: &str, tag: &str) -> Result<Pipe, String> {
    let connected = Pipe::connect(pipe_name).map_err(|e| format!("{tag}: cannot connect to '{pipe_name}': {e}"));
    // A connected socket works without its file, and nobody else has to connect.
    if let Some(dir) = std::path::Path::new(pipe_name).parent() {
        let _ = std::fs::remove_dir_all(dir);
    }
    connected
}
