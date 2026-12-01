//! Page « Homelab » de screenview : allumer / éteindre les serveurs depuis le PC.
//!
//! Même chemin que le téléphone : le PC ne fait qu'une DEMANDE à wol-pi (SSH sur son
//! IP Tailscale, commande imposée côté Pi), et c'est le Pi qui réveille (Wake-on-LAN)
//! ou orchestre l'extinction (invités un par un, puis `shutdown +1`). Aucun secret
//! Proxmox sur le PC.
//!
//! - Clé du PC : %APPDATA%\PurpleOps\wolpi_ed25519 (créée par install-pc-control.ps1,
//!   lisible par l'utilisateur seul) ; clé d'hôte de wol-pi épinglée dans
//!   %APPDATA%\PurpleOps\wolpi_known_hosts.
//! - Client : ssh.exe de Windows (OpenSSH intégré), sans fenêtre de console.
//! - État des machines : `power status` (vu par le Pi, par le LAN), toutes les 60 s
//!   quand la page est affichée (60 s) ; avancement d'une extinction : `job <id>` toutes les 4 s.

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Command;
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::app_dir;
use crate::log;

pub const PI_HOST: &str = "100.117.55.112";
const STATUS_EVERY: Duration = Duration::from_secs(60);
const JOB_EVERY: Duration = Duration::from_secs(4);

pub struct Machine {
    pub id: &'static str,
    pub name: &'static str,
    pub sub: &'static str,
}

/// Ordre d'affichage = ordre de « Tout allumer » (SOC d'abord).
pub const MACHINES: [Machine; 4] = [
    Machine { id: "f4blox", name: "F4BLOX", sub: "SOC · Wazuh, n8n, Paperclip" },
    Machine { id: "pve", name: "pve", sub: "Velociraptor, nrj-hub" },
    Machine { id: "proxmox", name: "proxmox", sub: "GPU · soc-display, Zeek" },
    Machine { id: "pbs", name: "BU (PBS)", sub: "Sauvegarde" },
];

#[derive(Clone, Debug, PartialEq)]
pub enum Pi {
    /// Clé du PC absente : lancer install-pc-control.ps1.
    Unconfigured,
    Unknown,
    Ok,
    Error(String),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Job {
    pub id: String,
    pub target: String,
    pub state: String,
    pub step: String,
    pub nodes: Vec<(String, String)>,
    pub blocked: Option<(String, String)>,
}

impl Job {
    pub fn terminal(&self) -> bool {
        matches!(self.state.as_str(), "done" | "failed" | "cancelled")
    }

    pub fn parse(json: &str) -> Option<Job> {
        let v: serde_json::Value = serde_json::from_str(json.trim()).ok()?;
        let s = |k: &str| v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string();
        let nodes = v
            .get("nodes")
            .and_then(|n| n.as_object())
            .map(|o| o.iter().map(|(k, x)| (k.clone(), x.as_str().unwrap_or("").to_string())).collect())
            .unwrap_or_default();
        let blocked = v.get("blocked").and_then(|b| b.as_object()).map(|b| {
            let g = |k: &str| b.get(k).and_then(|x| x.as_str()).unwrap_or("?").to_string();
            (g("node"), g("ids"))
        });
        let id = s("id");
        (!id.is_empty()).then(|| Job { id, target: s("target"), state: s("state"), step: s("step"), nodes, blocked })
    }

    /// Texte d'avancement d'une machine pendant le job.
    pub fn node(&self, id: &str) -> Option<&str> {
        self.nodes.iter().find(|(k, _)| k == id).map(|(_, v)| v.as_str())
    }
}

/// `{"proxmox":true,"pve":false,…}`
pub fn parse_status(json: &str) -> Option<HashMap<String, bool>> {
    let v: serde_json::Value = serde_json::from_str(json.trim()).ok()?;
    Some(v.as_object()?.iter().filter_map(|(k, x)| x.as_bool().map(|b| (k.clone(), b))).collect())
}

/// Réponse de wake-request -> texte.
pub fn wake_text(out: &str) -> &'static str {
    match out.lines().rev().map(str::trim).find(|l| matches!(*l, "sent" | "already_up" | "no_link" | "error" | "rejected")) {
        Some("sent") => "réveil : paquet envoyé, démarrage en cours…",
        Some("already_up") => "déjà allumé",
        Some("no_link") => "réveil impossible : pas de lien réseau (câble, carte hors tension)",
        Some("error") => "réveil : échec d'envoi sur wol-pi",
        Some("rejected") => "réveil refusé par wol-pi (cible hors liste)",
        _ => "réveil : réponse inattendue de wol-pi",
    }
}

#[derive(Clone)]
pub struct Snapshot {
    pub pi: Pi,
    pub status: HashMap<String, bool>,
    pub job: Option<Job>,
    pub notes: HashMap<String, String>,
    pub busy: Option<String>,
    pub journal: Vec<String>,
}

struct Shared {
    snap: Snapshot,
    visible: bool,
}

enum Req {
    Refresh,
    Wake(Vec<&'static str>),
    Off(String),
    Decide(String),
}

pub struct Lab {
    shared: Arc<Mutex<Shared>>,
    tx: Sender<Req>,
}

fn key_path() -> PathBuf {
    app_dir().join("wolpi_ed25519")
}

fn known_hosts_path() -> PathBuf {
    app_dir().join("wolpi_known_hosts")
}

pub fn configured() -> bool {
    key_path().exists() && known_hosts_path().exists()
}

/// Appel SSH vers wol-pi (compte `wol` = réveil, `power` = extinction).
/// Erreur = texte lisible.
pub fn ssh(user: &str, cmd: &str) -> Result<String, String> {
    if !configured() {
        return Err("PC non configuré (install-pc-control.ps1)".into());
    }
    let exe = std::env::var_os("SystemRoot")
        .map(|r| PathBuf::from(r).join(r"System32\OpenSSH\ssh.exe"))
        .filter(|p| p.exists())
        .unwrap_or_else(|| PathBuf::from("ssh"));
    let mut c = Command::new(exe);
    c.arg("-i").arg(key_path())
        .args(["-o", "IdentitiesOnly=yes", "-o", "BatchMode=yes", "-o", "StrictHostKeyChecking=yes"])
        // Entre guillemets et en « / » : le chemin contient « Lenovo PC », ssh découpe les
        // valeurs aux espaces et interprète certains « \ ».
        .arg("-o").arg(format!("UserKnownHostsFile=\"{}\"", known_hosts_path().display().to_string().replace('\\', "/")))
        .args(["-o", "ConnectTimeout=8", "-o", "ServerAliveInterval=5", "-o", "ServerAliveCountMax=3", "-o", "LogLevel=ERROR"])
        .args(["-l", user, PI_HOST, cmd]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let out = c.output().map_err(|e| format!("ssh introuvable ({e})"))?;
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if out.status.code() == Some(255) {
        let e = String::from_utf8_lossy(&out.stderr);
        return Err(if e.contains("Permission denied") {
            format!("clé du PC refusée pour « {user} » (sudo purpleops-keys add sur le Pi)")
        } else if e.contains("Host key verification failed") || e.contains("REMOTE HOST IDENTIFICATION") {
            "clé d'hôte de wol-pi inconnue ou DIFFÉRENTE de l'épinglée : refus".into()
        } else if e.contains("timed out") || e.contains("unreachable") || e.contains("refused") {
            "wol-pi injoignable (Tailscale ?)".into()
        } else {
            format!("SSH : {}", e.trim().lines().last().unwrap_or("erreur"))
        });
    }
    Ok(stdout)
}

impl Lab {
    pub fn new() -> Lab {
        let pi = if configured() { Pi::Unknown } else { Pi::Unconfigured };
        let snap = Snapshot { pi, status: HashMap::new(), job: None, notes: HashMap::new(), busy: None, journal: Vec::new() };
        let shared = Arc::new(Mutex::new(Shared { snap, visible: false }));
        let (tx, rx) = mpsc::channel::<Req>();
        let sh = shared.clone();
        thread::spawn(move || {
            let mut last_status: Option<Instant> = None;
            loop {
                let (visible, job_active) = {
                    let s = sh.lock().unwrap();
                    (s.visible, s.snap.job.as_ref().is_some_and(|j| !j.terminal()))
                };
                let wait = if job_active { JOB_EVERY } else { Duration::from_secs(2) };
                let req = rx.recv_timeout(wait).ok();
                match req {
                    Some(Req::Refresh) => last_status = None,
                    Some(Req::Wake(ids)) => {
                        for id in ids {
                            set_busy(&sh, Some(format!("réveil de {id}…")));
                            let msg = match ssh("wol", id) {
                                Ok(out) => wake_text(&out).to_string(),
                                Err(e) => format!("réveil : {e}"),
                            };
                            note(&sh, id, &msg);
                            journal(&sh, &format!("{id} · {msg}"));
                        }
                        set_busy(&sh, None);
                        // Un nœud réveillé met ~1 min à répondre : on revérifie dans 45 s.
                        last_status = Some(Instant::now() - STATUS_EVERY + Duration::from_secs(45));
                    }
                    Some(Req::Off(target)) => {
                        set_busy(&sh, Some(format!("demande d'extinction de {target}…")));
                        let cmd = if target == "all" { "off-all".to_string() } else { format!("off {target}") };
                        match ssh("power", &cmd) {
                            Ok(out) if out.starts_with("job=") => {
                                let id = out.trim_start_matches("job=").trim().to_string();
                                journal(&sh, &format!("extinction de {target} acceptée par wol-pi (job {})", tail(&id)));
                                sh.lock().unwrap().snap.job = Some(Job { id, target, state: "queued".into(), step: "demande acceptée".into(), ..Default::default() });
                            }
                            Ok(out) if out.starts_with("error=busy") => journal(&sh, "une extinction est déjà en cours sur wol-pi"),
                            Ok(out) if out.starts_with("error=pc_not_configured") => journal(&sh, "PC non déclaré sur wol-pi"),
                            Ok(out) => journal(&sh, &format!("extinction refusée : {out}")),
                            Err(e) => journal(&sh, &format!("extinction : {e}")),
                        }
                        set_busy(&sh, None);
                    }
                    Some(Req::Decide(d)) => {
                        let id = sh.lock().unwrap().snap.job.as_ref().map(|j| j.id.clone());
                        if let Some(id) = id {
                            let cmd = if d == "abort" { format!("cancel {id}") } else { format!("decide {id} {d}") };
                            match ssh("power", &cmd) {
                                Ok(out) if out.starts_with("ok=") => journal(&sh, &format!("décision envoyée : {d}")),
                                Ok(out) => journal(&sh, &format!("décision refusée : {out}")),
                                Err(e) => journal(&sh, &format!("décision : {e}")),
                            }
                        }
                    }
                    None => {}
                }
                // Avancement du job en cours.
                let job_id = sh.lock().unwrap().snap.job.as_ref().filter(|j| !j.terminal()).map(|j| j.id.clone());
                if let Some(id) = job_id {
                    match ssh("power", &format!("job {id}")) {
                        Ok(out) => {
                            if let Some(j) = Job::parse(&out) {
                                if j.terminal() {
                                    journal(&sh, &format!("extinction de {} : {}", j.target, match j.state.as_str() {
                                        "done" => "terminée", "cancelled" => "annulée", _ => "arrêtée, rien n'a été forcé" }));
                                    last_status = None;
                                }
                                let mut s = sh.lock().unwrap();
                                s.snap.job = Some(j);
                                s.snap.pi = Pi::Ok;
                            }
                        }
                        Err(e) => sh.lock().unwrap().snap.pi = Pi::Error(e),
                    }
                }
                // État des machines, vu par le Pi.
                if visible && configured() && last_status.is_none_or(|t| t.elapsed() >= STATUS_EVERY) {
                    last_status = Some(Instant::now());
                    let r = ssh("power", "status");
                    let mut s = sh.lock().unwrap();
                    match r.as_deref().map(parse_status) {
                        Ok(Some(st)) => {
                            // Une note de réveil s'efface quand la machine est vue allumée.
                            s.snap.notes.retain(|k, _| st.get(k) != Some(&true));
                            s.snap.status = st;
                            s.snap.pi = Pi::Ok;
                        }
                        Ok(None) => s.snap.pi = Pi::Error(format!("réponse inattendue : {}", r.unwrap_or_default())),
                        Err(e) => s.snap.pi = Pi::Error(e.clone()),
                    }
                } else if !configured() {
                    sh.lock().unwrap().snap.pi = Pi::Unconfigured;
                }
            }
        });
        Lab { shared, tx }
    }

    pub fn set_visible(&self, v: bool) {
        self.shared.lock().unwrap().visible = v;
        if v {
            let _ = self.tx.send(Req::Refresh);
        }
    }

    pub fn snapshot(&self) -> Snapshot {
        self.shared.lock().unwrap().snap.clone()
    }

    pub fn wake(&self, ids: Vec<&'static str>) {
        journal(&self.shared, &format!("réveil demandé : {}", ids.join(", ")));
        let _ = self.tx.send(Req::Wake(ids));
    }

    pub fn off(&self, target: &str) {
        journal(&self.shared, &format!("extinction demandée : {target}"));
        let _ = self.tx.send(Req::Off(target.to_string()));
    }

    pub fn decide(&self, d: &str) {
        let _ = self.tx.send(Req::Decide(d.to_string()));
    }
}

fn set_busy(sh: &Arc<Mutex<Shared>>, b: Option<String>) {
    sh.lock().unwrap().snap.busy = b;
}

fn note(sh: &Arc<Mutex<Shared>>, id: &str, msg: &str) {
    sh.lock().unwrap().snap.notes.insert(id.to_string(), msg.to_string());
}

fn journal(sh: &Arc<Mutex<Shared>>, line: &str) {
    log(&format!("homelab : {line}"));
    let mut s = sh.lock().unwrap();
    s.snap.journal.push(format!("[{}] {line}", crate::home::clock()));
    let n = s.snap.journal.len();
    if n > 4 {
        s.snap.journal.drain(..n - 4);
    }
}

pub fn tail(id: &str) -> &str {
    &id[id.len().saturating_sub(11)..]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn job_parse() {
        let j = Job::parse(r#"{"id":"20261130-213706-7b72","target":"f4blox","caller":"x","state":"blocked","step":"invités","nodes":{"f4blox":"invités qui résistent : 122"},"blocked":{"node":"f4blox","ids":"122"},"started":1}"#).unwrap();
        assert_eq!(j.state, "blocked");
        assert_eq!(j.node("f4blox"), Some("invités qui résistent : 122"));
        assert_eq!(j.blocked, Some(("f4blox".into(), "122".into())));
        assert!(!j.terminal());
        let d = Job::parse(r#"{"id":"a","target":"all","state":"done","step":"terminé","nodes":{},"blocked":null}"#).unwrap();
        assert!(d.terminal() && d.blocked.is_none());
        assert!(Job::parse("error=unknown").is_none());
    }

    #[test]
    fn status_and_wake() {
        let s = parse_status(r#"{"proxmox":false,"pve":true,"f4blox":true,"pbs":false,"pc":true}"#).unwrap();
        assert_eq!(s.get("pve"), Some(&true));
        assert_eq!(s.get("proxmox"), Some(&false));
        assert!(parse_status("error=rejected").is_none());
        assert_eq!(wake_text("cd / && x\nsent\n"), "réveil : paquet envoyé, démarrage en cours…");
        assert_eq!(wake_text("already_up"), "déjà allumé");
        assert!(wake_text("bla").contains("inattendue"));
        assert_eq!(tail("20261130-213706-7b72"), "213706-7b72");
    }
}
