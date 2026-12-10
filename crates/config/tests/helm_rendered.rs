//! The Helm chart's node configs load under the validation `meshuptime serve` applies.
//!
//! Reads every render in `MESHUPTIME_HELM_RENDERS` (`cargo xtask helm test` points it at fresh
//! renders) or, by default, the chart's committed goldens. Each `<pod>.toml` in a ConfigMap is
//! loaded with the pod's environment and a stub DNS resolver, so a key the chart renders that
//! the server does not know, or a combination it rejects, fails here instead of in a pod. The
//! stub answers in the address family of the render's Services (`ipFamilies`), as the cluster's
//! DNS would, so a member that listens in another family than its Service gives it is refused
//! by the server's own check.

use meshuptime_config::{Config, MeshMode};
use std::cell::RefCell;
use std::collections::BTreeSet;
use std::io::Write;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::rc::Rc;

fn renders_dir() -> PathBuf {
    match std::env::var_os("MESHUPTIME_HELM_RENDERS") {
        Some(dir) => PathBuf::from(dir),
        None => PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../deploy/helm/meshuptime/tests/golden"),
    }
}

/// The `<name>.toml: |` entries of a rendered ConfigMap, as (name, TOML). The chart writes each
/// as a literal block indented by four spaces under `data:`.
fn config_files(render: &str) -> Vec<(String, String)> {
    let mut files = Vec::new();
    let mut current: Option<(String, Vec<&str>)> = None;
    for line in render.lines() {
        if let Some((_, body)) = current.as_mut() {
            if line.is_empty() {
                body.push("");
                continue;
            }
            if let Some(rest) = line.strip_prefix("    ") {
                body.push(rest);
                continue;
            }
        }
        // Any other line ends the block being read.
        if let Some((name, body)) = current.take() {
            files.push((name, body.join("\n")));
        }
        if let Some(key) = line
            .strip_prefix("  ")
            .and_then(|l| l.strip_suffix(": |").or_else(|| l.strip_suffix(": |-")))
            && key.ends_with(".toml")
            && !key.starts_with(' ')
        {
            current = Some((key.to_string(), Vec::new()));
        }
    }
    if let Some((name, body)) = current {
        files.push((name, body.join("\n")));
    }
    files
}

/// The one address family (`IPv4` or `IPv6`) the render's Services list under `ipFamilies`.
fn service_family(render: &str) -> Option<String> {
    let mut families = BTreeSet::new();
    let mut lines = render.lines();
    while let Some(line) = lines.next() {
        // A single-stack Service lists one family, on the next line.
        if line.trim() == "ipFamilies:"
            && let Some(item) = lines.next().and_then(|l| l.trim().strip_prefix("- "))
        {
            families.insert(item.to_string());
        }
    }
    assert!(
        families.len() <= 1,
        "Services in several families: {families:?}"
    );
    families.into_iter().next()
}

fn family(ip: IpAddr) -> &'static str {
    if ip.is_ipv4() { "IPv4" } else { "IPv6" }
}

#[test]
fn every_rendered_node_config_loads() {
    let dir = renders_dir();
    let mut renders: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("reading {}: {e}", dir.display()))
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "yaml"))
        .collect();
    renders.sort();
    assert!(!renders.is_empty(), "no renders in {}", dir.display());

    let mut ipv6_sets = Vec::new();
    for render in renders {
        let set = render.file_stem().unwrap().to_string_lossy().to_string();
        let text = std::fs::read_to_string(&render).unwrap();
        let services = service_family(&text)
            .unwrap_or_else(|| panic!("{set}: no Service names its ipFamilies"));
        // What the cluster's DNS answers for a member's own Service, in the Services' family.
        let service_ip: IpAddr = if services == "IPv6" {
            ipv6_sets.push(set.clone());
            "fd00:10:43::a".parse().unwrap()
        } else {
            "10.43.0.10".parse().unwrap()
        };
        let files = config_files(&text);
        assert!(!files.is_empty(), "{set}: no <pod>.toml in a ConfigMap");
        let mut founders = Vec::new();
        // Each member's enrollment endpoint as the server derives it, and its sponsors.
        let mut members: Vec<(String, String, BTreeSet<String>)> = Vec::new();
        for (name, toml) in &files {
            let pod = name.strip_suffix(".toml").unwrap();
            let mut file = tempfile::Builder::new().suffix(".toml").tempfile().unwrap();
            file.write_all(toml.as_bytes()).unwrap();
            // The pod's environment: the StatefulSet passes its name as MESHUPTIME__NODE__NAME.
            let env = vec![("MESHUPTIME__NODE__NAME".to_string(), pod.to_string())];
            let resolved = Rc::new(RefCell::new(Vec::new()));
            let seen = Rc::clone(&resolved);
            let resolve = move |host: &str, port: u16| -> std::io::Result<Vec<SocketAddr>> {
                seen.borrow_mut().push(host.to_string());
                Ok(vec![SocketAddr::new(service_ip, port)])
            };
            let config = Config::load_with(Some(file.path()), &env, &resolve)
                .unwrap_or_else(|e| panic!("{set}/{name} is rejected: {e}\n{toml}"));

            assert_eq!(config.node.name, pod, "{set}/{name}: node.name");
            assert_eq!(config.mesh.mode, MeshMode::Mesh, "{set}/{name}: mesh.mode");
            let o = config
                .orchestration
                .as_ref()
                .unwrap_or_else(|| panic!("{set}/{name}: no [orchestration]"));
            let advertised = o
                .advertised()
                .unwrap_or_else(|e| panic!("{set}/{name}: {e}"));
            match o.advertise_host.parse::<IpAddr>() {
                // exposure.mode loadBalancer: the member's own address, advertised as it is.
                Ok(ip) => {
                    assert!(
                        resolved.borrow().is_empty() && o.gossip_advertise_host.is_none(),
                        "{set}/{name}: an IP address is never resolved (gossip_advertise_host {:?}, resolved {:?})",
                        o.gossip_advertise_host,
                        resolved.borrow()
                    );
                    assert_eq!(
                        advertised.gossip,
                        SocketAddr::new(ip, o.gossip_listen.port()),
                        "{set}/{name}: gossip is advertised on the member's own address"
                    );
                }
                // exposure.mode clusterIP: the member's own Service, resolved once for gossip.
                Err(_) => {
                    assert!(
                        o.advertise_host.starts_with(&format!("{pod}.")),
                        "{set}/{name}: advertise_host {} is not the pod's own Service",
                        o.advertise_host
                    );
                    assert_eq!(
                        *resolved.borrow(),
                        vec![o.advertise_host.clone()],
                        "{set}/{name}: the gossip host is resolved once, and is advertise_host"
                    );
                }
            }
            assert!(o.verify_endpoint, "{set}/{name}: verify_endpoint");
            // The server checks the mesh listeners against the advertised family; the API and
            // metrics listeners are reached at the pod's address, which is in that family too.
            let advertised_family = family(advertised.gossip.ip());
            assert_eq!(
                advertised_family, services,
                "{set}/{name}: advertises {} but its Services are {services}",
                advertised.gossip
            );
            let listeners = [Some(config.http.listen), config.metrics.listen];
            for listen in listeners.into_iter().flatten() {
                assert_eq!(
                    family(listen.ip()),
                    advertised_family,
                    "{set}/{name}: listens on {listen}, advertises {}",
                    advertised.gossip
                );
            }
            let auto = o
                .auto_join
                .as_ref()
                .unwrap_or_else(|| panic!("{set}/{name}: no [orchestration.auto_join]"));
            assert!(
                !(auto.may_init && auto.package_file.is_some()),
                "{set}/{name}: a member joining with a package never founds the mesh"
            );
            if auto.may_init || auto.package_file.is_some() {
                founders.push(name.clone());
            }
            let enroll = advertised
                .enroll
                .unwrap_or_else(|| panic!("{set}/{name}: no enrollment endpoint"));
            let sponsors: BTreeSet<String> = auto.sponsors.iter().cloned().collect();
            assert_eq!(
                sponsors.len(),
                auto.sponsors.len(),
                "{set}/{name}: a sponsor listed twice: {:?}",
                auto.sponsors
            );
            members.push((name.clone(), enroll, sponsors));
        }
        // Every member has its own address, and its sponsors are exactly the other members'
        // enrollment endpoints, written the way those members advertise them.
        let endpoints: BTreeSet<String> = members.iter().map(|m| m.1.clone()).collect();
        assert_eq!(
            endpoints.len(),
            members.len(),
            "{set}: members share an address"
        );
        for (name, enroll, sponsors) in &members {
            let others: BTreeSet<String> =
                endpoints.iter().filter(|e| *e != enroll).cloned().collect();
            assert_eq!(
                *sponsors, others,
                "{set}/{name}: sponsors are every other member's enrollment endpoint"
            );
        }
        // One member founds the mesh (or joins it from a package); every other one auto-joins.
        assert_eq!(founders.len(), 1, "{set}: founders {founders:?}");
        assert!(
            founders[0].ends_with("-0.toml"),
            "{set}: founder {founders:?}"
        );
    }
    // The family check runs on an IPv6 render too, not only on the IPv4 default.
    assert!(
        !ipv6_sets.is_empty(),
        "no IPv6 render in {}: the listen/advertise family check never meets IPv6",
        dir.display()
    );
}

#[test]
fn the_services_family_is_read_from_ip_families() {
    let render = "\
kind: Service
spec:
  ipFamilyPolicy: SingleStack
  ipFamilies:
    - IPv6
  publishNotReadyAddresses: true
";
    assert_eq!(service_family(render).as_deref(), Some("IPv6"));
    assert_eq!(service_family("kind: Service\n"), None);
}

#[test]
fn config_files_reads_each_literal_block() {
    let render = "\
kind: ConfigMap
data:
  a-0.toml: |
    [node]
    name = \"a-0\"

    [mesh]
      mode = \"mesh\"
  a-1.toml: |
    [node]
---
kind: Service
";
    assert_eq!(
        config_files(render),
        vec![
            (
                "a-0.toml".to_string(),
                "[node]\nname = \"a-0\"\n\n[mesh]\n  mode = \"mesh\"".to_string()
            ),
            ("a-1.toml".to_string(), "[node]".to_string()),
        ]
    );
}
