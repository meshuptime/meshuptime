//! Developer automation for the meshuptime workspace (`cargo xtask <command>`).

mod ci;
use xtask::cluster;
mod corrosion;
mod corrosion_pq;
mod helm;
mod helm_e2e;
mod openapi;
mod smoke;
mod testing;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use std::path::PathBuf;

#[derive(Parser)]
#[command(name = "xtask", about = "meshuptime developer automation")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Manage the pinned Corrosion binary.
    Corrosion {
        #[command(subcommand)]
        command: CorrosionCommand,
    },
    /// Regenerate `openapi/openapi.json` (or verify it with `--check`).
    Openapi {
        /// Fail if the committed document differs from a fresh generation.
        #[arg(long)]
        check: bool,
    },
    /// Run what CI's check and unit stages run: format, clippy, the OpenAPI contract,
    /// cargo-deny and the unit tests.
    Ci,
    /// Run a test tier.
    Test {
        #[command(subcommand)]
        tier: TestTier,
    },
    /// Build the node and netem images for the host architecture.
    Image,
    /// An orchestrated mesh on Docker (deploy/compose/mesh.yml).
    Cluster {
        #[command(subcommand)]
        command: ClusterCommand,
    },
    /// The Helm chart (deploy/helm/meshuptime): pinned tools, lint and static tests.
    Helm {
        #[command(subcommand)]
        command: HelmCommand,
    },
}

#[derive(Subcommand)]
enum HelmCommand {
    /// Download and checksum-verify the pinned helm, kubeconform and k3d into target/tools.
    Tools,
    /// Print the path of the checksum-verified Helm executable used by packaging.
    Binary,
    /// `helm lint --strict` with every values set in tests/values.
    Lint,
    /// Golden renders, invalid values, kubeconform, determinism, what routes and the web pods'
    /// policies may reach, and the server's config check.
    Test {
        /// Rewrite the golden files from fresh renders (review the diff before committing).
        #[arg(long)]
        update: bool,
    },
    /// Package the chart as a byte-reproducible archive (`<out>/meshuptime-<version>.tgz`), with
    /// image digests written into a copy of its values.yaml; prints the archive's SHA-256.
    Package {
        /// The chart's version: SemVer without a leading v (the release tag v1.2.3 gives 1.2.3).
        #[arg(long)]
        version: String,
        /// The chart's appVersion: the tag the images were pushed under (v1.2.3).
        #[arg(long, value_name = "TAG")]
        app_version: String,
        /// Registry/project under which CI published the node and web images.
        #[arg(long)]
        registry_image: Option<String>,
        /// Pin an image by digest: node=sha256:… (image.digest) or web=sha256:… (web.image.digest).
        #[arg(long = "digest", value_name = "IMAGE=DIGEST")]
        digests: Vec<String>,
        /// The folder the archive is written to.
        #[arg(long, value_name = "DIR")]
        out: PathBuf,
    },
    /// The chart end to end on a throwaway k3d cluster (mu-e2e): install, replication,
    /// restart, scale, wipe, upgrade, network policy, LoadBalancer exposure (on a pinned
    /// MetalLB), a second release joining the mesh, and the sticky web console. Needs Docker and
    /// network access (the MetalLB manifest and images); builds meshuptime/node:dev and
    /// meshuptime/web:dev first.
    E2e {
        /// Leave the cluster running afterwards (it is deleted by default).
        #[arg(long)]
        keep: bool,
        /// Use this local image instead of building meshuptime/node:dev from this checkout.
        #[arg(long, value_name = "REF")]
        image: Option<String>,
        /// Use this local image instead of building meshuptime/web:dev from this checkout.
        #[arg(long, value_name = "REF")]
        web_image: Option<String>,
    },
    /// Run the two lost-volume scenarios in a new mu-e2e namespace on an existing k3d test cluster.
    Recovery {
        #[arg(long)]
        cluster: String,
        /// Already-built local node image to import. No web image is needed.
        #[arg(long)]
        image: String,
    },
}

#[derive(Subcommand)]
enum ClusterCommand {
    /// Init node-a, then enroll and join the others (C through B).
    Up {
        #[arg(long, default_value_t = 3)]
        nodes: usize,
        /// Third octet of 10.88.N.0/24: choose a free subnet for a separate project.
        #[arg(long, default_value_t = 1)]
        subnet_octet: u8,
        #[arg(long, default_value = cluster::IMAGE)]
        image: String,
        #[arg(long, default_value = "meshuptime")]
        project: String,
    },
    /// Stop the mesh (`--volumes` also deletes the nodes' data).
    Down {
        #[arg(long)]
        volumes: bool,
        #[arg(long, default_value = "meshuptime")]
        project: String,
    },
    /// Cut a node's database gossip (`--db`), peer protocol (`--app`), or both.
    Partition {
        node: char,
        #[arg(long)]
        db: bool,
        #[arg(long)]
        app: bool,
        #[arg(long, default_value = "meshuptime")]
        project: String,
    },
    /// Undo `partition`.
    Heal {
        node: char,
        #[arg(long, default_value = "meshuptime")]
        project: String,
    },
}

#[derive(Subcommand)]
enum TestTier {
    /// `cargo test --workspace` (no external dependencies).
    Unit,
    /// Live tests against the pinned native Corrosion binaries (stock and post-quantum).
    Integration,
    /// The orchestrated Docker mesh (needs Docker and `cargo xtask image`); one mesh at a time.
    Distributed,
}

#[derive(Subcommand)]
enum CorrosionCommand {
    /// Download and checksum-verify the pinned Corrosion release binary.
    Fetch {
        /// Target triple (defaults to the host).
        #[arg(long)]
        target: Option<String>,
    },
    /// Build Corrosion v1.0.0 with the post-quantum gossip patch (patches/corrosion/v1.0.0).
    BuildPatched {
        /// Target GNU/Linux triple for an image cross-build (defaults to the host).
        #[arg(long)]
        target: Option<String>,
    },
    /// Start one native agent, write a row, read it back.
    Smoke {
        /// Omit `admin.path` to demonstrate the agent's admin-socket requirement.
        #[arg(long)]
        no_admin_path: bool,
    },
}

fn repo_root() -> Result<PathBuf> {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest_dir
        .parent()
        .map(PathBuf::from)
        .context("xtask must live one level below the repository root")
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let root = repo_root()?;
    match cli.command {
        Command::Corrosion { command } => match command {
            CorrosionCommand::Fetch { target } => {
                let triple = target.unwrap_or_else(|| corrosion::host_triple().to_string());
                let bin = corrosion::fetch(&root, &triple)?;
                println!(
                    "corrosion {} ({triple}) ready at {}",
                    corrosion::PINNED_VERSION,
                    bin.display()
                );
            }
            CorrosionCommand::BuildPatched { target } => {
                let triple = target
                    .as_deref()
                    .unwrap_or_else(|| corrosion::host_triple());
                let bin = corrosion_pq::build_patched(&root, triple)?;
                println!(
                    "corrosion {} ({}) ready at {}",
                    corrosion_pq::BUILD_LABEL,
                    triple,
                    bin.display()
                );
            }
            CorrosionCommand::Smoke { no_admin_path } => {
                let bin = corrosion::fetch(&root, corrosion::host_triple())?;
                smoke::run(&bin, &root, !no_admin_path)?;
            }
        },
        Command::Ci => ci::run(&root)?,
        Command::Openapi { check } => {
            if check {
                openapi::check(&root)?;
            } else {
                openapi::write(&root)?;
            }
        }
        Command::Image => cluster::build_images(&root)?,
        Command::Helm { command } => match command {
            HelmCommand::Tools => helm::tools(&root)?,
            HelmCommand::Binary => println!("{}", helm::HELM.fetch(&root)?.display()),
            HelmCommand::Lint => helm::lint(&root)?,
            HelmCommand::Test { update } => helm::test(&root, update)?,
            HelmCommand::Package {
                version,
                app_version,
                registry_image,
                digests,
                out,
            } => helm::package(
                &root,
                &helm::PackageOptions {
                    version: &version,
                    app_version: &app_version,
                    registry_image: registry_image.as_deref(),
                    digests: &digests,
                    out: &out,
                },
            )?,
            HelmCommand::E2e {
                keep,
                image,
                web_image,
            } => {
                helm_e2e::run(
                    &root,
                    &helm_e2e::Options {
                        keep,
                        image,
                        web_image,
                    },
                )?;
            }
            HelmCommand::Recovery { cluster, image } => {
                helm_e2e::recovery(&root, &cluster, &image)?;
            }
        },
        Command::Cluster { command } => match command {
            ClusterCommand::Up {
                nodes,
                image,
                project,
                subnet_octet,
            } => cluster::Cluster::new(&root, &project, subnet_octet).up(&image, nodes)?,
            ClusterCommand::Down { volumes, project } => {
                cluster::Cluster::new(&root, &project, 1).down(volumes)?;
            }
            ClusterCommand::Partition {
                node,
                db,
                app,
                project,
            } => {
                let (db, app) = if db || app { (db, app) } else { (true, true) };
                cluster::Cluster::new(&root, &project, 1).partition(node, db, app)?;
            }
            ClusterCommand::Heal { node, project } => {
                cluster::Cluster::new(&root, &project, 1).heal(node)?;
            }
        },
        Command::Test { tier } => match tier {
            TestTier::Unit => testing::run_unit(&root)?,
            TestTier::Integration => {
                let bin = corrosion::fetch(&root, corrosion::host_triple())?;
                corrosion_pq::build_patched(&root, corrosion::host_triple())?;
                testing::run_integration(&root, &bin)?;
            }
            TestTier::Distributed => {
                let status = std::process::Command::new("cargo")
                    .args([
                        "test",
                        "-p",
                        "meshuptime-distributed-tests",
                        "--features",
                        "distributed",
                        "--",
                        "--test-threads",
                        "1",
                    ])
                    .current_dir(&root)
                    .status()
                    .context("running the distributed tests")?;
                if !status.success() {
                    anyhow::bail!("distributed tests failed");
                }
            }
        },
    }
    Ok(())
}
