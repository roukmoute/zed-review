fn main() -> anyhow::Result<()> {
    let args = std::env::args_os().skip(1).collect::<Vec<_>>();
    zed_review_core::run_command(&args)
        .ok_or_else(|| anyhow::anyhow!("Expected --review or a review server command"))?
}
