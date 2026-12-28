//! Database operations used by the normal Desktop startup and settings UI.
use super::*;
use tuka_store::desktop::Database;
#[derive(Clone, Copy, clap::ValueEnum, PartialEq)]
enum Command {
    Status,
    Keygen,
    Encrypt,
    Decrypt,
    Verify,
    Recover,
}

#[derive(Parser)]
#[command(bin_name = "tukad db")]
struct Options {
    #[arg(value_enum)]
    command: Command,
    #[arg(long)]
    data_dir: Option<PathBuf>,
    #[arg(long)]
    db_key_file: Option<PathBuf>,
    #[arg(long,action=clap::ArgAction::Set,default_value_t=false,require_equals=true,num_args=0..=1,default_missing_value="true")]
    db_key_stdin: bool,
    #[arg(long)]
    out: Option<PathBuf>,
    #[arg(long,action=clap::ArgAction::Set,default_value_t=false,require_equals=true,num_args=0..=1,default_missing_value="true")]
    json: bool,
}
pub(super) fn credentials(stdin: bool, file: Option<PathBuf>) -> Result<Credentials> {
    if stdin {
        let (key, id, provider) = db_key()?;
        Credentials::new(key, &id, &provider)
    } else {
        let path = file.or_else(|| std::env::var_os("TUKA_DB_KEY_FILE").map(PathBuf::from));
        Credentials::file(path.as_deref().filter(|v| !v.as_os_str().is_empty()))
    }
}
pub(super) fn run() -> Result<()> {
    let options = Options::parse_from(product_args().into_iter().skip(1));
    use Command::*;
    if options.command == Keygen {
        Credentials::generate(&options.out.ok_or(Error::Input)?)?;
        if options.json {
            println!("{}", json!({"created":true}));
        }
        return Ok(());
    }
    let dir = profile_dir(options.data_dir);
    if options.command != Status {
        std::fs::create_dir_all(&dir).map_err(|_| Error::Storage)?;
        let db = Database::lock(&dir)?;
        match options.command {
            Recover => db.recover()?,
            Verify => db.verify(&credentials(options.db_key_stdin, options.db_key_file)?)?,
            Encrypt | Decrypt => db.convert(
                &credentials(options.db_key_stdin, options.db_key_file)?,
                options.command == Encrypt,
            )?,
            _ => unreachable!(),
        }
    }
    let meta = Database::status(&dir)?;
    if options.json {
        println!(
            "{}",
            serde_json::to_string(&meta).map_err(|_| Error::Storage)?
        );
    } else {
        println!(
            "Database: {}\nFormat: {}\nKey provider: {}",
            dir.join("sessions/tuka.db").display(),
            meta.format,
            meta.key_provider
        );
    }
    Ok(())
}
