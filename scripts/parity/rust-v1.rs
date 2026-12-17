use free_worker_core::{db::bootstrap, services::backup::create_backup, settings::set_setting};
use std::path::Path;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let file = Path::new("synthetic-rust.sqlite");
    let conn = bootstrap(file, false)?;
    set_setting(&conn, "restore_marker", "synthetic-rust")?;
    drop(conn);
    let backup = create_backup(
        file,
        &std::env::args().nth(1).ok_or("passphrase")?,
        Path::new("."),
        Default::default(),
    )?;
    std::fs::rename(backup.file_path, "rust-v1-backup.fwbak")?;
    Ok(())
}
