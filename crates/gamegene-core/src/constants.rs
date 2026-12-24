//! Centralized constants and tunables.
//!
//! This is the single place to change the app's identity or scan tuning.
//! Nothing else in the codebase should hard-code these values — refer here so
//! a rename or a performance tweak is a one-line change.

/// Product name. Shown in the window title and used to derive config paths.
pub const APP_NAME: &str = "GameGene";

/// One-line tagline shown in the UI header.
pub const APP_TAGLINE: &str = "Single-player memory editor";

/// Folder name used under the OS config directory to store cheat tables.
pub const CONFIG_DIR_NAME: &str = "gamegene";

/// File extension for saved cheat tables.
pub const TABLE_FILE_EXT: &str = "ggtable";

/// Bytes read per `read` call while scanning a region. Larger = fewer syscalls
/// but more transient memory. 4 MiB is a good balance for desktop games.
pub const SCAN_CHUNK_SIZE: usize = 4 * 1024 * 1024;

/// When re-scanning a candidate list, adjacent candidates whose addresses fall
/// within this many bytes are coalesced into a single read instead of one read
/// syscall per address. Turns a dense next-scan from millions of tiny reads
/// into a handful of block reads.
pub const NEXT_SCAN_BLOCK: usize = 64 * 1024;

/// Upper bound on results the UI will render at once. The scan engine keeps all
/// matches; this only caps what the table view materializes so a huge "unknown
/// initial value" scan cannot freeze the UI.
pub const MAX_RESULTS_DISPLAY: usize = 5_000;

/// Upper bound on candidates a known-value first scan will keep. A too-common
/// value (scanning for `0` or `1` over a multi-GB game) can match hundreds of
/// millions of slots; at ~24 bytes per candidate that is gigabytes of RAM. On
/// hitting this the scan stops and reports truncation, prompting the user for a
/// more specific value. "Unknown" scans never truncate: they store bytes and a
/// bit per slot, and turn into a candidate list only once this many or fewer are
/// left.
pub const MAX_SCAN_MATCHES: usize = 10_000_000;

/// Size of one unit of parallel scan work. Regions are split into pieces no
/// larger than this so the thread pool load-balances even across a few huge
/// regions. A multiple of 8 (the widest value) so every piece boundary lands
/// on an aligned slot, making parallel results identical to serial.
pub const SCAN_WORK_ITEM: u64 = 16 * 1024 * 1024;

/// Upper bound on the pointer-looking values one pointer scan will hold.
///
/// The scanner records every 8-byte-aligned value that points into mapped
/// memory, at 16 bytes per record. A multi-GB game with a dense managed heap
/// yields tens of millions of them, so without a cap the scan can consume
/// hundreds of megabytes before it starts searching — the same failure the
/// value scanner has [`MAX_SCAN_MATCHES`] for. 8M records is ~128 MB.
pub const MAX_POINTER_RECORDS: usize = 8_000_000;

/// How often (milliseconds) frozen table entries are re-written to memory.
pub const FREEZE_INTERVAL_MS: u64 = 100;

/// How often (milliseconds) an idle window is drawn again, which is how often
/// the live values in it are re-read.
pub const REFRESH_INTERVAL_MS: u64 = 100;

/// How many "unchanged" narrowing passes the drop-fluctuating-values filter
/// runs, and how long it waits between them. Sampling the candidates across
/// several instants (rather than the two a single "unchanged" scan compares)
/// is what separates a value that merely happened to be equal twice from one
/// that is genuinely at rest.
pub const SETTLE_PASSES: u8 = 4;
/// Milliseconds between the filter's passes — long enough that an animating or
/// per-frame-recomputed value is caught changing at least once.
pub const SETTLE_INTERVAL_MS: u64 = 250;

/// Newest cheat-table format this build reads. Bump when the schema changes, so
/// that a file from a newer build is refused with a clear message.
pub const TABLE_FORMAT_VERSION: u32 = 2;

/// The format of a table that holds nothing newer than format 1 did. Written
/// whenever that is enough, so builds from before 0.23.0 can still open it.
pub const TABLE_FORMAT_BASE: u32 = 1;

/// Pointer width assumed when dereferencing pointer chains. GameGene targets
/// 64-bit games; 32-bit support would key this off the target process.
pub const POINTER_SIZE: usize = 8;
