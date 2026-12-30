//! `shared-core assets mod`: published asset packs as a mod that a player installs.

use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use clap::{Args, Subcommand};
use serde::Serialize;
use sg_assets::{
    verify_mod, ManifestTrustStore, ManifestVerifier, ModPackBuilder, ModPackEntry, ModReceipt,
    SignedAssetManifest,
};
use sg_cli::keys::parse_verifying_key;

#[derive(Args, Debug)]
pub struct ModArgs {
    #[command(subcommand)]
    command: ModCommand,
}

#[derive(Subcommand, Debug)]
enum ModCommand {
    /// Join published asset packs into one `.tre` archive for clients that do not stream.
    ///
    /// The same packs always make the same archive. Next to it goes a receipt that proves what is
    /// in it.
    Build(ModBuildArgs),
    /// Check that a mod holds exactly what its receipt says, and print what a client with it has.
    Verify(ModVerifyArgs),
}

#[derive(Args, Debug)]
struct ModBuildArgs {
    /// Directory of a pack, with `manifest.json` and `blobs/<sha256>.tre` as `assets build` writes
    /// them. Repeat for each pack.
    #[arg(long = "pack", required = true)]
    packs: Vec<PathBuf>,
    #[command(flatten)]
    check: ModCheckArgs,
    /// The `.tre` archive to write. Its receipt is written as `<name>.receipt.json` beside it.
    #[arg(long)]
    out: PathBuf,
}

#[derive(Args, Debug)]
struct ModVerifyArgs {
    /// The installed `.tre` archive.
    #[arg(long)]
    archive: PathBuf,
    /// Its receipt (default: `<name>.receipt.json` beside it).
    #[arg(long)]
    receipt: Option<PathBuf>,
    #[command(flatten)]
    check: ModCheckArgs,
}

#[derive(Args, Debug)]
struct ModCheckArgs {
    /// `<publisher>=<public key>`: a galaxy or creator whose packs to accept, with its Ed25519 key
    /// in Base64. Repeat for each.
    #[arg(long = "trust", required = true)]
    trust: Vec<String>,
    /// The client's own `misc/object_template_crc_string_table.iff`, extracted from its archives.
    /// Packs with object templates need it.
    #[arg(long)]
    client_table: Option<PathBuf>,
    /// Permit loopback `http://` URLs in the manifests, for local dev/CI.
    #[arg(long)]
    allow_loopback_http: bool,
    /// Optional Unix timestamp (seconds) used for expiry verification.
    #[arg(long)]
    now_unix: Option<u64>,
}

impl ModCheckArgs {
    fn verifier(&self) -> Result<ManifestVerifier> {
        let mut trust = ManifestTrustStore::empty();
        for pin in &self.trust {
            // A key in Base64 may end in `=`.
            let (publisher, key) = pin
                .split_once('=')
                .context("--trust takes <publisher>=<public key>")?;
            trust
                .pin_origin_key(publisher, parse_verifying_key(key)?)
                .with_context(|| format!("invalid publisher `{publisher}`"))?;
        }
        Ok(ManifestVerifier::new(trust).with_allow_loopback_http(self.allow_loopback_http))
    }

    fn client_table(&self) -> Result<Option<Vec<u8>>> {
        self.client_table.as_deref().map(read).transpose()
    }

    fn now_unix(&self) -> u64 {
        self.now_unix.unwrap_or_else(crate::current_unix_secs)
    }
}

pub fn run(args: ModArgs) -> Result<()> {
    match args.command {
        ModCommand::Build(args) => build(&args),
        ModCommand::Verify(args) => verify(&args),
    }
}

fn read(path: &Path) -> Result<Vec<u8>> {
    fs::read(path).with_context(|| format!("failed to read `{}`", path.display()))
}

fn receipt_beside(archive: &Path) -> PathBuf {
    archive.with_extension("receipt.json")
}

/// A file beside the one it is for, removed with the value unless it was moved to its place or
/// [left there](Self::leave).
struct Beside(PathBuf);

impl Beside {
    fn of(path: &Path, purpose: &str) -> PathBuf {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let process = std::process::id();
        path.with_file_name(format!(".{name}.{process}.{purpose}"))
    }

    fn holding(path: &Path, bytes: &[u8]) -> io::Result<Self> {
        let staged = Self(Self::of(path, "new"));
        let mut file = fs::File::create(&staged.0)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(staged)
    }

    /// Another name for the file at `path`, or a copy where a file can only have one.
    fn keeping(path: &Path) -> io::Result<Option<Self>> {
        if !path.try_exists()? {
            return Ok(None);
        }
        // One that was left here before is all there is of an earlier mod.
        let mut place = Self::of(path, "old");
        for number in 2.. {
            if !place.try_exists()? {
                break;
            }
            place = Self::of(path, &format!("{number}.old"));
        }
        let kept = Self(place);
        if fs::hard_link(path, &kept.0).is_err() {
            fs::copy(path, &kept.0)?;
        }
        Ok(Some(kept))
    }

    /// Lets the file stay, and says where it is.
    fn leave(mut self) -> PathBuf {
        std::mem::take(&mut self.0)
    }
}

impl Drop for Beside {
    fn drop(&mut self) {
        if !self.0.as_os_str().is_empty() {
            let _ = fs::remove_file(&self.0);
        }
    }
}

/// Writes two files that belong together. If either cannot be written, what was there before stays.
/// If the first cannot be put back, the error says where its earlier contents are.
fn replace_both(first: (&Path, &[u8]), second: (&Path, &[u8])) -> Result<()> {
    replace_both_by(first, second, |from, to| fs::rename(from, to))
}

/// [`replace_both`] with `rename` to move files to their places.
fn replace_both_by(
    first: (&Path, &[u8]),
    second: (&Path, &[u8]),
    rename: impl Fn(&Path, &Path) -> io::Result<()>,
) -> Result<()> {
    let failed = |path: &Path| format!("failed to write `{}`", path.display());
    let new_first = Beside::holding(first.0, first.1).with_context(|| failed(first.0))?;
    let new_second = Beside::holding(second.0, second.1).with_context(|| failed(second.0))?;
    let old_first = Beside::keeping(first.0).with_context(|| failed(first.0))?;

    rename(&new_first.0, first.0).with_context(|| failed(first.0))?;
    let Err(error) = rename(&new_second.0, second.0) else {
        return Ok(());
    };
    let problem = match old_first {
        Some(old) => rename(&old.0, first.0).err().map(|undo| {
            let (first, kept) = (first.0.display(), old.leave());
            let kept = kept.display();
            format!(
                "cannot put back `{first}` either ({undo}); its earlier contents are in `{kept}`"
            )
        }),
        None => fs::remove_file(first.0).err().map(|undo| {
            format!(
                "cannot remove `{}` again either ({undo})",
                first.0.display()
            )
        }),
    };
    let failure = Err(error).with_context(|| failed(second.0));
    match problem {
        Some(problem) => failure.context(problem),
        None => failure,
    }
}

fn build(args: &ModBuildArgs) -> Result<()> {
    let mut builder = ModPackBuilder::new(args.check.verifier()?, args.check.now_unix());
    for dir in &args.packs {
        let manifest = read(&dir.join("manifest.json"))?;
        let signed = SignedAssetManifest::from_json_bytes(&manifest)
            .with_context(|| format!("invalid manifest in `{}`", dir.display()))?;
        let blobs = dir.join("blobs");
        builder
            .add_pack(signed, |chunk| {
                read(&blobs.join(format!("{}.tre", chunk.sha256)))
            })
            .with_context(|| format!("cannot use the asset pack in `{}`", dir.display()))?;
    }
    let built = builder.build(args.check.client_table()?.as_deref())?;

    let receipt = receipt_beside(&args.out);
    if let Some(dir) = args.out.parent() {
        fs::create_dir_all(dir).with_context(|| format!("cannot create `{}`", dir.display()))?;
    }
    replace_both(
        (&args.out, &built.archive),
        (&receipt, &serde_json::to_vec_pretty(&built.receipt)?),
    )?;

    println!("mod={}", args.out.display());
    println!("receipt={}", receipt.display());
    println!("sha256={}", built.receipt.archive_sha256);
    print_packs(&built.receipt.packs)?;
    let name = args.out.file_name().unwrap_or_default().to_string_lossy();
    println!();
    println!(
        "To install it, copy {name} into the game's folder. In the [SharedFile] section of the"
    );
    println!(
        "client's configuration add the line below, with a number in place of N that is higher"
    );
    println!("than in every other searchTree and searchPath line and no higher than");
    println!("maxSearchPriority, which may have to be raised. Then restart the game.");
    println!("  searchTree_00_N={name}");
    println!();
    println!("If the client reads loose files before archives (such as SWG Source), build the mod");
    println!(
        "with that client's loose misc/object_template_crc_string_table.iff as --client-table"
    );
    println!(
        "and also add searchAbsolute=M to [SharedFile] with M above the client's own archives"
    );
    println!("and below N (for example searchAbsolute=9 with searchTree_00_11={name}).");
    Ok(())
}

fn verify(args: &ModVerifyArgs) -> Result<()> {
    let receipt_path = match &args.receipt {
        Some(path) => path.clone(),
        None => receipt_beside(&args.archive),
    };
    let receipt: ModReceipt = serde_json::from_slice(&read(&receipt_path)?)
        .with_context(|| format!("invalid receipt `{}`", receipt_path.display()))?;
    let archive = read(&args.archive)?;
    let packs = verify_mod(
        &archive,
        &receipt,
        args.check.client_table()?.as_deref(),
        &args.check.verifier()?,
        args.check.now_unix(),
    )
    .with_context(|| format!("`{}` is not what it should be", args.archive.display()))?;
    println!("verified=ok");
    print_packs(&packs)
}

/// The claims as an Origin Adapter takes them, such as in `client_asset_packs`.
#[derive(Serialize)]
struct Claim<'a> {
    pack_id: &'a str,
    catalog_hash: &'a str,
}

fn print_packs(packs: &[ModPackEntry]) -> Result<()> {
    let mut claims = Vec::new();
    for pack in packs {
        println!("pack={} publisher={}", pack.pack_id, pack.publisher);
        claims.extend(pack.claims.iter().map(|claim| Claim {
            pack_id: claim.id.as_str(),
            catalog_hash: claim.catalog_hash.as_deref().unwrap_or_default(),
        }));
    }
    println!("client_asset_packs={}", serde_json::to_string(&claims)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(dir: &Path) -> Vec<String> {
        let entries = fs::read_dir(dir).unwrap();
        let mut names: Vec<_> = entries
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort_unstable();
        names
    }

    #[test]
    fn a_mod_and_its_receipt_are_replaced_together_or_not_at_all() {
        let dir = std::env::temp_dir().join(format!("sg-cli-mods-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let (archive, receipt) = (dir.join("mod.tre"), dir.join("mod.receipt.json"));
        let write = |bytes: &[u8], receipt: &Path| {
            replace_both((&archive, bytes), (receipt, bytes)).map_err(|error| error.to_string())
        };
        write(b"one", &receipt).unwrap();
        write(b"two", &receipt).unwrap();
        let written = ["mod.receipt.json", "mod.tre"];
        assert_eq!(names(&dir), written);
        assert_eq!(fs::read(&archive).unwrap(), b"two");
        assert_eq!(fs::read(&receipt).unwrap(), b"two");

        // The receipt cannot be written, or cannot be moved to its place.
        assert!(write(b"three", &dir.join("missing").join("mod.receipt.json")).is_err());
        let taken = dir.join("taken");
        fs::create_dir(&taken).unwrap();
        assert!(write(b"three", &taken).unwrap_err().contains("taken"));
        assert_eq!(fs::read(&archive).unwrap(), b"two");
        assert_eq!(fs::read(&receipt).unwrap(), b"two");
        assert_eq!(names(&dir), [&written[..], &["taken"]].concat());

        // Nor does half of a first mod stay behind.
        fs::remove_file(&archive).unwrap();
        fs::remove_file(&receipt).unwrap();
        assert!(write(b"three", &taken).is_err());
        assert_eq!(names(&dir), ["taken"]);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_mod_that_cannot_be_put_back_is_kept_and_the_error_says_where() {
        let dir = std::env::temp_dir().join(format!("sg-cli-mods-kept-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let (archive, receipt) = (dir.join("mod.tre"), dir.join("mod.receipt.json"));
        replace_both((&archive, b"one"), (&receipt, b"one")).unwrap();

        // The new archive gets to its place. Neither the receipt nor the old archive does.
        let moves = std::cell::Cell::new(0);
        let once = |from: &Path, to: &Path| {
            moves.set(moves.get() + 1);
            match moves.get() {
                1 => fs::rename(from, to),
                2 => Err(io::Error::other("no receipt")),
                _ => Err(io::Error::other("no way back")),
            }
        };
        let error = replace_both_by((&archive, b"two"), (&receipt, b"two"), once).unwrap_err();
        assert_eq!(moves.get(), 3);
        let kept: Vec<_> = names(&dir)
            .into_iter()
            .filter(|name| name.ends_with(".old"))
            .map(|name| dir.join(name))
            .collect();
        assert_eq!(kept.len(), 1, "{:?}", names(&dir));
        assert_eq!(fs::read(&kept[0]).unwrap(), b"one");
        assert_eq!(names(&dir).len(), 3, "nothing else stays behind");
        // Not even the next attempt touches it.
        replace_both((&archive, b"three"), (&receipt, b"three")).unwrap();
        assert_eq!(fs::read(&kept[0]).unwrap(), b"one");
        assert_eq!(names(&dir).len(), 3);
        let error = format!("{error:#}");
        for part in [&*kept[0].to_string_lossy(), "no receipt", "no way back"] {
            assert!(error.contains(part), "{error}");
        }
        fs::remove_dir_all(&dir).unwrap();
    }
}
