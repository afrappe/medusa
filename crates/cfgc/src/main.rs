#![cfg_attr(
    not(test),
    deny(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::print_stdout,
        clippy::print_stderr
    )
)]

use std::fs;
use std::path::PathBuf;

use anyhow::Result;
use cfgc::{compile_file, load_verifying_key, sign_wasm_file, verify_bytes, write_keypair};
use clap::{Parser, Subcommand};
use tracing::info;
use tracing_subscriber::EnvFilter;

#[derive(Debug, Parser)]
#[command(
    name = "cfgc",
    about = "Medusa declarative configuration compiler and WASM Ed25519 signing CLI"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Validate and compile a YAML/JSON topology and plugin configuration to an immutable binary
    Compile {
        #[arg(short, long)]
        input: PathBuf,

        #[arg(short, long)]
        output: PathBuf,
    },

    /// Generate a development Ed25519 keypair for signing WASM plugins
    Keygen {
        #[arg(long, default_value = ".dev-certs/wasm-signing.key")]
        private: PathBuf,

        #[arg(long, default_value = ".dev-certs/wasm-signing.pub")]
        public: PathBuf,
    },

    /// Sign a compiled .wasm plugin with an Ed25519 private key
    Sign {
        #[arg(long)]
        key: PathBuf,

        #[arg(long)]
        wasm: PathBuf,

        #[arg(short, long)]
        output: Option<PathBuf>,
    },

    /// Verify a .wasm plugin against an Ed25519 public key and detached signature
    Verify {
        #[arg(long)]
        pubkey: PathBuf,

        #[arg(long)]
        wasm: PathBuf,

        #[arg(long)]
        sig: PathBuf,
    },
}

fn main() -> Result<()> {
    let env_filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt().with_env_filter(env_filter).init();

    let cli = Cli::parse();

    match cli.command {
        Commands::Compile { input, output } => {
            let compiled = compile_file(&input, &output)?;
            info!(
                input = %input.display(),
                output = %output.display(),
                bytes = compiled.bytes.len(),
                nodes = compiled.node_count,
                edges = compiled.edge_count,
                plugins = compiled.plugin_count,
                sha256 = %compiled.sha256_hex,
                "compiled configuration artifact"
            );
        }
        Commands::Keygen { private, public } => {
            let verifying_key = write_keypair(&private, &public)?;
            info!(
                private_key = %private.display(),
                public_key = %public.display(),
                public_hex = %hex::encode(verifying_key.to_bytes()),
                "generated Ed25519 plugin signing keypair"
            );
        }
        Commands::Sign { key, wasm, output } => {
            let sig_path = output.unwrap_or_else(|| {
                let mut os = wasm.as_os_str().to_os_string();
                os.push(".sig");
                PathBuf::from(os)
            });
            let sig = sign_wasm_file(&key, &wasm, &sig_path)?;
            info!(
                wasm = %wasm.display(),
                signature = %sig_path.display(),
                sig_hex_prefix = %hex::encode(&sig.to_bytes()[..8]),
                "signed WASM plugin with Ed25519"
            );
        }
        Commands::Verify { pubkey, wasm, sig } => {
            let verifying_key = load_verifying_key(&pubkey)?;
            let wasm_bytes = fs::read(&wasm)?;
            let sig_bytes = fs::read(&sig)?;
            verify_bytes(&verifying_key, &wasm_bytes, &sig_bytes)?;
            info!(
                wasm = %wasm.display(),
                signature = %sig.display(),
                "verified Ed25519 WASM plugin signature"
            );
        }
    }

    Ok(())
}
