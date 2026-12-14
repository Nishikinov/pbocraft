use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use pbocraft::pbo::reader::{unpack_pbo, PboReader};
use pbocraft::pbo::writer::{pack_dir, PackOptions};
use std::fs;
use std::path::{Path, PathBuf};

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

#[derive(Parser, Debug)]
#[command(name = "pbocraft", version, about = "Fast Arma 3 PBO pack/unpack tool")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Unpack a PBO file
    Unpack {
        /// Input PBO file
        input: PathBuf,
        /// Output directory (default: <pbo_stem>/ next to PBO)
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Keep prefix as subdirectory in output
        #[arg(short = 'x', long = "prefix")]
        keep_prefix: bool,
        /// Do not write pbo.json metadata
        #[arg(long)]
        no_pbo_json: bool,
    },
    /// Pack a directory into a PBO file
    Pack {
        /// Input directory
        input: PathBuf,
        /// Output directory (default: current working directory)
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Disable LZSS compression
        #[arg(long)]
        no_compress: bool,
        /// Minimum byte savings required to keep a compressed entry (default: 16)
        #[arg(long, default_value_t = 16usize)]
        min_compress_gain: usize,
        /// Number of worker threads (default: available parallelism)
        #[arg(long)]
        threads: Option<usize>,
        /// Override PBO prefix header
        #[arg(long)]
        prefix: Option<String>,
        /// Override PBO product header
        #[arg(long)]
        product: Option<String>,
        /// Override PBO version header
        #[arg(long)]
        version: Option<String>,
    },
    /// List entries in a PBO file
    List {
        /// Input PBO file
        input: PathBuf,
    },
    /// Show PBO info
    Info {
        /// Input PBO file
        input: PathBuf,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Commands::Unpack { input, output, keep_prefix, no_pbo_json } => {
            cmd_unpack(&input, output.as_deref(), keep_prefix, no_pbo_json)
        }
        Commands::Pack {
            input,
            output,
            no_compress,
            min_compress_gain,
            threads,
            prefix,
            product,
            version,
        } => cmd_pack(
            &input,
            output.as_deref(),
            !no_compress,
            min_compress_gain,
            threads,
            prefix,
            product,
            version,
        ),
        Commands::List { input } => cmd_list(&input),
        Commands::Info { input } => cmd_info(&input),
    }
}

fn cmd_unpack(
    input: &Path,
    output: Option<&Path>,
    keep_prefix: bool,
    no_pbo_json: bool,
) -> Result<()> {
    if !input.is_file() {
        bail!("input PBO not found: {}", input.display());
    }
    let out_dir = match output {
        Some(p) => p.to_path_buf(),
        None => default_unpack_dir(input)?,
    };

    // No pre-creation: unpack creates the output tree only after
    // structure and SHA1 verification has passed.
    let report = unpack_pbo(input, &out_dir, keep_prefix)
        .with_context(|| format!("failed to unpack {}", input.display()))?;

    if no_pbo_json {
        // Use the path actually written (it moves under the prefix dir with -x).
        if let Some(meta_path) = &report.json_path {
            let _ = fs::remove_file(meta_path);
        }
    }

    println!(
        "unpacked {} entries ({} bytes) -> {}",
        report.files_extracted,
        report.bytes_written,
        out_dir.display()
    );
    if !no_pbo_json {
        if let Some(meta_path) = &report.json_path {
            println!("wrote {}", meta_path.display());
        }
    }
    Ok(())
}

fn cmd_pack(
    input: &Path,
    output: Option<&Path>,
    compress: bool,
    min_compress_gain: usize,
    threads: Option<usize>,
    prefix: Option<String>,
    product: Option<String>,
    version: Option<String>,
) -> Result<()> {
    if !input.is_dir() {
        bail!("input directory not found: {}", input.display());
    }
    let dir_name = input
        .file_name()
        .ok_or_else(|| anyhow::anyhow!("cannot determine directory name"))?
        .to_string_lossy()
        .to_string();
    let out_dir = output
        .map(|p| p.to_path_buf())
        .unwrap_or(std::env::current_dir()?);
    fs::create_dir_all(&out_dir)?;
    let out_pbo = out_dir.join(format!("{}.pbo", dir_name));

    let mut options = PackOptions::default();
    options.compress = compress;
    options.min_compress_gain = min_compress_gain;
    options.threads = threads;
    options.prefix = prefix;
    if let Some(product) = product {
        options.properties.insert("product".to_string(), product);
    }
    if let Some(version) = version {
        options.properties.insert("version".to_string(), version);
    }
    let report = pack_dir(input, &out_pbo, &options)
        .with_context(|| format!("failed to pack {}", input.display()))?;

    let meta = fs::metadata(&out_pbo)?;
    println!(
        "packed {} files ({} -> {} bytes, {} compressed) -> {} ({} bytes)",
        report.files,
        report.original_bytes,
        report.stored_bytes,
        report.compressed_files,
        out_pbo.display(),
        meta.len()
    );
    Ok(())
}

fn cmd_list(input: &Path) -> Result<()> {
    let reader = PboReader::open_unverified(input)
        .with_context(|| format!("failed to open {}", input.display()))?;
    for e in reader.entries() {
        let comp = if e.is_compressed() { "C" } else { "-" };
        println!(
            "{}\t{}\t{}\t{}",
            comp,
            e.header.data_size,
            e.effective_size(),
            e.filename()
        );
    }
    eprintln!("{} entries", reader.entries().len());
    Ok(())
}

fn cmd_info(input: &Path) -> Result<()> {
    let reader = PboReader::open_unverified(input)
        .with_context(|| format!("failed to open {}", input.display()))?;
    let meta = fs::metadata(input)?;
    let entries = reader.entries();
    let total_data: u64 = entries.iter().map(|e| e.header.data_size as u64).sum();
    let total_unpacked: u64 = entries.iter().map(|e| e.effective_size() as u64).sum();
    println!("file: {}", input.display());
    println!("size: {} bytes", meta.len());
    println!("entries: {}", entries.len());
    println!("data_size: {} bytes", total_data);
    println!("unpacked_size: {} bytes", total_unpacked);
    println!("hash: {}", hex_bytes(reader.hash()));
    if reader.properties().is_empty() {
        println!("properties: (none)");
    } else {
        println!("properties:");
        for (k, v) in reader.properties() {
            println!("  {}={}", k, v);
        }
    }
    Ok(())
}

fn default_unpack_dir(input: &Path) -> Result<PathBuf> {
    let stem = input
        .file_stem()
        .ok_or_else(|| anyhow::anyhow!("invalid input file name"))?;
    let parent = input.parent().unwrap_or(Path::new("."));
    Ok(parent.join(stem))
}

fn hex_bytes(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{:02x}", b));
    }
    s
}

