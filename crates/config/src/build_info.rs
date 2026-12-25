pub const STABLE_CHANNEL: &str = "stable";
pub const NIGHTLY_CHANNEL: &str = "nightly";

pub const STABLE_FUNGI_DIR: &str = ".fungi";
pub const NIGHTLY_FUNGI_DIR: &str = ".fungi-nightly";

pub const STABLE_RPC_ADDRESS: &str = "127.0.0.1:0";
pub const NIGHTLY_RPC_ADDRESS: &str = "127.0.0.1:0";

const CHANNEL: &str = match option_env!("FUNGI_DIST_CHANNEL") {
    Some(value) => value,
    None => NIGHTLY_CHANNEL,
};

pub fn dist_channel() -> &'static str {
    match CHANNEL {
        NIGHTLY_CHANNEL | "dev" => NIGHTLY_CHANNEL,
        STABLE_CHANNEL | "release" | "" => STABLE_CHANNEL,
        _ => NIGHTLY_CHANNEL,
    }
}

pub fn is_nightly() -> bool {
    dist_channel() == NIGHTLY_CHANNEL
}

pub fn default_fungi_dir_name() -> &'static str {
    if is_nightly() {
        NIGHTLY_FUNGI_DIR
    } else {
        STABLE_FUNGI_DIR
    }
}

pub fn default_rpc_address() -> &'static str {
    if is_nightly() {
        NIGHTLY_RPC_ADDRESS
    } else {
        STABLE_RPC_ADDRESS
    }
}

// A single, NUL-delimited record for offline release verification. The linker
// may reorder or merge independent literals used by the CLI.
const COMMIT: &str = match option_env!("FUNGI_BUILD_COMMIT") {
    Some(value) => value,
    None => "unknown",
};
const PREFIX: &str = concat!("\0fungi-build-v1:", env!("CARGO_PKG_VERSION"), ":");
const SIZE: usize = PREFIX.len() + CHANNEL.len() + 1 + COMMIT.len() + 1;
#[used]
static BUILD_MARKER: [u8; SIZE] = {
    let mut bytes = [0; SIZE];
    let (prefix, rest) = bytes.split_at_mut(PREFIX.len());
    prefix.copy_from_slice(PREFIX.as_bytes());
    let (channel, rest) = rest.split_at_mut(CHANNEL.len());
    channel.copy_from_slice(CHANNEL.as_bytes());
    rest[0] = b':';
    let (_, rest) = rest.split_at_mut(1);
    let (commit, _) = rest.split_at_mut(COMMIT.len());
    commit.copy_from_slice(COMMIT.as_bytes());
    bytes
};

pub fn build_commit() -> &'static str {
    // Keep a live reference even when release builds discard unused sections.
    std::hint::black_box(&BUILD_MARKER);
    COMMIT
}

pub fn build_time() -> &'static str {
    option_env!("FUNGI_BUILD_TIME").unwrap_or("unknown")
}
