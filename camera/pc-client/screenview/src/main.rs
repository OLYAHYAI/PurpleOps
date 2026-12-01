//! screenview — client PC (Windows) de l'écran USB de PurpleOps.
//!
//! Double-clic : page d'accueil au thème du téléphone (état de la liaison,
//! connexion automatique après 3 s, secours), puis la fenêtre du téléphone.
//! F12 ou image perdue : retour à l'accueil, d'où « Récupérer l'écran du
//! téléphone » coupe une session bloquée et rallume l'écran, sans toucher au
//! téléphone (voir home.rs). Le téléphone est trouvé seul (passerelle de la carte
//! « UsbNcm ») ; ce PC s'identifie par une clé gardée dans
//! %APPDATA%\PurpleOps\screenview.key. Première fois : « APPAIRER UN PC » dans
//! PurpleOps, la connexion se fait d'elle-même.
//!
//! Souris : gauche = doigt · molette = défiler · droit = Retour · milieu = Accueil
//! Clavier : texte (accents compris), Entrée, Effacer, flèches, Ctrl+A/C/V/X/Z ·
//!           Échap = Retour
//! Presse-papiers synchronisé dans les deux sens (texte).
//!
//! Fenêtre redimensionnable (proportions conservées) ; image réduite par moyenne
//! des pixels (texte net), décodée en pleine résolution.
//!
//! Options : [HOTE] [PORT] [--mbps N, défaut 16] · journal : %APPDATA%\PurpleOps\screenview.log
//! Protocole « PPSCR3 » : voir crates/screenctl/src/main.rs.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod bar;
mod home;
mod homelab;
mod ui;

use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::sync::mpsc::{self, Sender};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use minifb::{InputCallback, Key, KeyRepeat, MouseButton, MouseMode, Window, WindowOptions};
use openh264::decoder::Decoder;
use openh264::formats::YUVSource;

const PROTO: &str = "PPSCR3";
const MAX_WIN_H: usize = 960;
const MAX_MSG: usize = 16 << 20;
/// Signal de vie PC -> téléphone (le téléphone coupe la session après 7 s de silence).
const PING_EVERY: Duration = Duration::from_secs(2);
/// Sans aucun message du téléphone (qui envoie son signal toutes les 2 s) : image perdue.
const PHONE_SILENCE: Duration = Duration::from_secs(8);

// Codes clavier Linux (le téléphone les reçoit tels quels via uinput).
const KEY_BACK: u32 = 158;
const KEY_HOMEPAGE: u32 = 172;
const MOD_SHIFT: u32 = 1;
const MOD_CTRL: u32 = 2;
const MOD_ALT: u32 = 4;

fn main() {
    if let Err(e) = real_main() {
        log(&format!("erreur fatale : {e}"));
        message_box(&format!("screenview : {e}"));
        std::process::exit(1);
    }
}

fn real_main() -> io::Result<()> {
    let (mut host, mut port, mut mbps) = (None, 8099u16, 16u32);
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        if a == "--mbps" {
            mbps = args.next().and_then(|v| v.parse().ok()).unwrap_or(16);
        } else if let Ok(p) = a.parse::<u16>() {
            port = p;
        } else if a.len() != 32 {
            host = Some(a);
        }
    }
    // Sans fil par défaut : sans hôte en argument, réutiliser le dernier hôte
    // connecté (mémorisé) — typiquement l'IP Tailscale du téléphone. À défaut,
    // on retombe sur la découverte USB plus bas.
    if host.is_none() {
        host = load_last_host();
    }
    let key = load_or_create_key()?;
    let name = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "PC".into());
    log(&format!("démarrage, PC {name}"));

    // Recherche + priorité réseau en arrière-plan : la fenêtre d'attente reste fluide.
    let phone: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(host.clone()));
    if host.is_none() {
        let phone = phone.clone();
        thread::spawn(move || {
            let mut route_checked = false;
            loop {
                let found = find_phone();
                if found.is_some() && !route_checked {
                    route_checked = true;
                    fix_route_priority();
                }
                *phone.lock().unwrap() = found;
                thread::sleep(Duration::from_secs(2));
            }
        });
    }

    let mut fonts = ui::Fonts::load();
    let (key2, name2) = (key.clone(), name.clone());
    let mut home = home::Home::new(phone, port, key, name);
    let mut entry = home::Entry::Start;
    loop {
        match home.run(&mut fonts, entry)? {
            home::Exit::Quit => return Ok(()),
            home::Exit::Connected(s, h) => {
                log(&format!("connecté à {h}:{port}"));
                save_last_host(&h);
                let link = Link { host: h, port, key: key2.clone(), name: name2.clone() };
                entry = match session(s, mbps, &mut fonts, &link) {
                    Ok(End::Closed) => return Ok(()),
                    Ok(End::Home) => home::Entry::User,
                    Ok(End::Lost(why)) => home::Entry::Lost(why),
                    Ok(End::Rescued(msg)) => home::Entry::Rescued(msg),
                    Err(e) => {
                        log(&format!("session : {e}"));
                        home::Entry::Lost(format!("session interrompue : {e}"))
                    }
                };
            }
        }
    }
}

/// Connexion + poignée de main : Some(flux) si ce PC est autorisé, None s'il
/// n'est pas appairé. Utilisée pour l'image (0x05) et les commandes de secours.
fn connect_raw(host: &str, port: u16, key: &str, name: &str, timeout: Duration) -> io::Result<Option<TcpStream>> {
    let sa = format!("{host}:{port}").parse().map_err(|_| err("adresse invalide"))?;
    let mut s = TcpStream::connect_timeout(&sa, timeout)?;
    s.set_nodelay(true)?;
    s.set_read_timeout(Some(Duration::from_secs(10)))?;
    s.write_all(format!("{PROTO} {key} {name}\n").as_bytes())?;
    let mut st = [0u8; 1];
    s.read_exact(&mut st)?;
    Ok((st[0] == 0).then_some(s))
}

/// Dernière image décodée, en pleine résolution (RGB 8 bits).
struct Frame {
    w: usize,
    h: usize,
    rgb: Vec<u8>,
}
type Shown = Arc<Mutex<Option<Frame>>>;

/// Placement de l'image dans la fenêtre (proportions conservées, bandes noires).
#[derive(Clone, Copy, PartialEq)]
struct View {
    dw: usize, // écran du téléphone (coordonnées tactiles)
    dh: usize,
    ww: usize, // fenêtre
    wh: usize,
    x0: usize, // zone d'image dans la fenêtre
    y0: usize,
    fw: usize,
    fh: usize,
}

impl View {
    /// Taille de fenêtre initiale : ~90 % de MAX_WIN_H, proportions du téléphone.
    fn initial(dw: usize, dh: usize) -> (usize, usize) {
        let f = (dh as f32 / MAX_WIN_H as f32).max(1.0);
        ((dw as f32 / f).round() as usize, (dh as f32 / f).round() as usize)
    }

    fn new(dw: usize, dh: usize, ww: usize, wh: usize) -> Self {
        let (ww, wh) = (ww.max(1), wh.max(1));
        let s = (ww as f32 / dw as f32).min(wh as f32 / dh as f32);
        let fw = ((dw as f32 * s).round() as usize).clamp(1, ww);
        let fh = ((dh as f32 * s).round() as usize).clamp(1, wh);
        View { dw, dh, ww, wh, x0: (ww - fw) / 2, y0: (wh - fh) / 2, fw, fh }
    }

    fn to_dev(self, p: (f32, f32)) -> (u32, u32) {
        let x = ((p.0 - self.x0 as f32) * self.dw as f32 / self.fw as f32).max(0.0) as usize;
        let y = ((p.1 - self.y0 as f32) * self.dh as f32 / self.fh as f32).max(0.0) as usize;
        (x.min(self.dw - 1) as u32, y.min(self.dh - 1) as u32)
    }

    /// Réduction par moyenne des pixels (filtre « boîte ») : chaque pixel de la
    /// fenêtre est la moyenne du bloc d'image qu'il couvre. Le texte reste net au
    /// lieu d'être dentelé (un pixel sur 2,5 gardé auparavant). Calcul réparti sur
    /// les cœurs du processeur, par bandes de lignes.
    fn render(self, f: &Frame, out: &mut Vec<u32>) {
        out.clear();
        out.resize(self.ww * self.wh, 0);
        let cols: Vec<(usize, usize)> = (0..self.fw).map(|x| span(x, self.fw, f.w)).collect();
        let threads = thread::available_parallelism().map(|n| n.get()).unwrap_or(4).clamp(1, 8);
        let rows_per = self.fh.div_ceil(threads);
        let region = &mut out[self.y0 * self.ww..(self.y0 + self.fh) * self.ww];
        thread::scope(|sc| {
            for (band, chunk) in region.chunks_mut(rows_per * self.ww).enumerate() {
                let cols = &cols;
                sc.spawn(move || {
                    let mut acc = vec![[0u32; 3]; self.fw];
                    for (r, line) in chunk.chunks_mut(self.ww).enumerate() {
                        let oy = band * rows_per + r;
                        let (y0, y1) = span(oy, self.fh, f.h);
                        acc.iter_mut().for_each(|a| *a = [0; 3]);
                        for sy in y0..y1 {
                            let row = &f.rgb[sy * f.w * 3..(sy + 1) * f.w * 3];
                            for (a, &(x0, x1)) in acc.iter_mut().zip(cols) {
                                for px in row[x0 * 3..x1 * 3].chunks_exact(3) {
                                    a[0] += px[0] as u32;
                                    a[1] += px[1] as u32;
                                    a[2] += px[2] as u32;
                                }
                            }
                        }
                        let line = &mut line[self.x0..self.x0 + self.fw];
                        for ((dst, a), &(x0, x1)) in line.iter_mut().zip(&acc).zip(cols) {
                            let n = ((y1 - y0) * (x1 - x0)) as u32;
                            *dst = ((a[0] / n) << 16) | ((a[1] / n) << 8) | (a[2] / n);
                        }
                    }
                });
            }
        });
    }
}

/// Plage de pixels source [a, b) couverte par le pixel de sortie i (au moins un).
fn span(i: usize, n: usize, src: usize) -> (usize, usize) {
    let a = i * src / n;
    (a, ((i + 1) * src / n).max(a + 1).min(src))
}

/// Événements envoyés au téléphone (sans réponse).
enum Ev {
    Ping,
    Down(u32, u32),
    Move(u32, u32),
    Up,
    Key(u32, u32),
    Text(String),
    Clip(String),
    Scroll(u32, u32, i32),
}

impl Ev {
    fn encode(&self) -> Vec<u8> {
        let mut m = Vec::new();
        let mut put = |op: u8, v: &[u32]| {
            m.push(op);
            for x in v {
                m.extend_from_slice(&x.to_be_bytes());
            }
        };
        match self {
            Ev::Ping => put(0x00, &[]),
            Ev::Down(x, y) => put(0x10, &[*x, *y]),
            Ev::Move(x, y) => put(0x11, &[*x, *y]),
            Ev::Up => put(0x12, &[]),
            Ev::Key(c, mods) => put(0x20, &[*c, *mods]),
            Ev::Text(t) => {
                put(0x21, &[t.len() as u32]);
                m.extend_from_slice(t.as_bytes());
            }
            Ev::Clip(t) => {
                put(0x22, &[t.len() as u32]);
                m.extend_from_slice(t.as_bytes());
            }
            Ev::Scroll(x, y, dy) => put(0x30, &[*x, *y, *dy as u32]),
        }
        m
    }
}

/// Caractères tapés (disposition du PC déjà appliquée par Windows).
struct Chars(Sender<char>);
impl InputCallback for Chars {
    fn add_char(&mut self, c: u32) {
        if let Some(ch) = char::from_u32(c) {
            if !ch.is_control() {
                let _ = self.0.send(ch);
            }
        }
    }
}

/// De quoi envoyer une commande de secours au téléphone pendant la session.
struct Link {
    host: String,
    port: u16,
    key: String,
    name: String,
}

/// Fin d'une session.
enum End {
    /// « Récupérer l'écran » depuis la barre : résultat à afficher à l'accueil.
    Rescued(String),
    /// Fenêtre fermée par l'utilisateur : on quitte.
    Closed,
    /// F12 : retour à l'accueil.
    Home,
    /// Image / connexion perdue (raison).
    Lost(String),
}

/// Une session d'image.
fn session(mut s: TcpStream, mbps: u32, fonts: &mut ui::Fonts, link: &Link) -> io::Result<End> {
    s.write_all(&[0x05])?;
    s.write_all(&(mbps.clamp(1, 40) * 1_000_000).to_be_bytes())?;
    let dw = read_u32(&mut s)? as usize;
    let dh = read_u32(&mut s)? as usize;
    if dw == 0 || dh == 0 {
        return Err(err("taille d'écran invalide"));
    }
    s.set_read_timeout(None)?;
    let (iw, ih) = View::initial(dw, dh);

    let shown: Shown = Arc::new(Mutex::new(None));
    let stats = Arc::new(Mutex::new(String::new()));
    let alive = Arc::new(Mutex::new(true));
    let rx_seen = Arc::new(Mutex::new(Instant::now()));
    let pulse = Arc::new(AtomicBool::new(false));
    let (clip_tx, clip_rx) = mpsc::channel::<String>();
    {
        let (r, sh, st, al) = (s.try_clone()?, shown.clone(), stats.clone(), alive.clone());
        let (seen, pl) = (rx_seen.clone(), pulse.clone());
        thread::spawn(move || {
            if let Err(e) = recv_loop(r, sh, st, clip_tx, seen, pl) {
                log(&format!("flux interrompu : {e}"));
            }
            *al.lock().unwrap() = false;
        });
    }
    let (ev_tx, ev_rx) = mpsc::channel::<Ev>();
    {
        let mut w = s.try_clone()?;
        thread::spawn(move || {
            for e in ev_rx {
                if w.write_all(&e.encode()).is_err() {
                    break;
                }
            }
        });
    }
    // Signal de vie : sans lui, un téléphone dont le PC a disparu garderait la
    // session (et l'écran noir) ouverte ; avec, il la coupe après 7 s de silence.
    {
        let (tx, al) = (ev_tx.clone(), alive.clone());
        thread::spawn(move || {
            while *al.lock().unwrap() {
                if tx.send(Ev::Ping).is_err() {
                    break;
                }
                thread::sleep(PING_EVERY);
            }
        });
    }

    let opts = WindowOptions { resize: true, ..WindowOptions::default() };
    // Image du téléphone + barre de commandes en dessous (hors de l'image).
    let mut win = Window::new("PurpleOps — écran USB", iw, ih + bar::BAR_H, opts)
        .map_err(|e| err(&format!("fenêtre : {e}")))?;
    set_window_icon(&win);
    win.limit_update_rate(Some(Duration::from_millis(6)));
    let (ch_tx, ch_rx) = mpsc::channel::<char>();
    win.set_input_callback(Box::new(Chars(ch_tx)));
    let mut view = View::new(dw, dh, iw, ih);
    let mut pbuf = vec![0u32; iw * ih]; // image du téléphone
    let mut buf = vec![0u32; iw * (ih + bar::BAR_H)]; // fenêtre entière
    let mut last: Option<Frame> = None;
    let mut bar_st = bar::BarState::default();
    let mut bar_drawn: Option<(bar::BarState, usize)> = None;
    let mut bar_press: Option<bar::BarAct> = None;
    let mut bar_hold = false;
    let mut confirm_at: Option<Instant> = None;
    let mut ia_note_at: Option<Instant> = None;
    // Résultat d'une commande de secours lancée depuis la barre (fil à part).
    let cmd_res: Arc<Mutex<Option<(bar::BarAct, String)>>> = Arc::new(Mutex::new(None));

    let mut clip = ClipSync::new();
    let mut finger: Option<(u32, u32)> = None;
    let (mut prev_r, mut prev_m) = (false, false);
    let mut title = String::new();

    while win.is_open() {
        // Résultat d'une commande de la barre.
        if let Some((act, msg)) = cmd_res.lock().unwrap().take() {
            bar_st.busy = None;
            match act {
                bar::BarAct::Rescue => {
                    *alive.lock().unwrap() = false;
                    let _ = s.shutdown(std::net::Shutdown::Both);
                    return Ok(End::Rescued(msg));
                }
                _ => {
                    win.set_title(&format!("PurpleOps — {msg}"));
                    bar_st.ia_note = Some(if msg.contains("coupé") { "IA coupée".into() } else { "IA : échec".into() });
                    ia_note_at = Some(Instant::now());
                }
            }
        }
        if ia_note_at.is_some_and(|t| t.elapsed() > Duration::from_secs(4)) {
            ia_note_at = None;
            bar_st.ia_note = None;
        }
        if confirm_at.is_some_and(|t| t.elapsed() > Duration::from_secs(4)) {
            confirm_at = None;
            bar_st.confirm_ia = false;
        }
        // Pendant une récupération, le téléphone coupe lui-même cette session :
        // on attend sa réponse au lieu de conclure « connexion perdue ».
        let rescuing = bar_st.busy == Some(bar::BarAct::Rescue);
        if !*alive.lock().unwrap() && !rescuing {
            return Ok(End::Lost("connexion au téléphone interrompue".into()));
        }
        // Téléphone récent (signal de vie reçu au moins une fois) devenu muet.
        if !rescuing && pulse.load(Ordering::SeqCst) && rx_seen.lock().unwrap().elapsed() > PHONE_SILENCE {
            *alive.lock().unwrap() = false;
            let _ = s.shutdown(std::net::Shutdown::Both);
            return Ok(End::Lost(format!("plus de signal du téléphone depuis {} s", PHONE_SILENCE.as_secs())));
        }
        if win.is_key_pressed(Key::F12, KeyRepeat::No) {
            *alive.lock().unwrap() = false;
            let _ = s.shutdown(std::net::Shutdown::Both);
            return Ok(End::Home);
        }
        // Presse-papiers : téléphone -> PC, puis PC -> téléphone (avant les touches,
        // pour qu'un Ctrl+V juste après une copie colle bien le nouveau texte).
        for t in clip_rx.try_iter() {
            clip.apply_phone(&t);
        }
        if let Some(t) = clip.pc_changed() {
            let _ = ev_tx.send(Ev::Clip(t));
        }

        // Pointeur : sur l'image (doigt virtuel) ou sur la barre de commandes.
        let raw = win.get_mouse_pos(MouseMode::Clamp);
        let in_bar = raw.is_some_and(|p| p.1 >= view.wh as f32);
        let left = win.get_mouse_down(MouseButton::Left);
        let over = raw.filter(|_| in_bar).and_then(|p| bar::hit(view.ww, (p.0, p.1 - view.wh as f32)));
        bar_st.hover = over;
        // Clic sur la barre : appui et relâchement sur le même bouton, jamais envoyé
        // au téléphone (fonctionne même image figée ou écran noir).
        // Appui commencé sur la barre : tout le geste lui appartient (même si le
        // pointeur glisse ensuite sur l'image), il n'est jamais envoyé au téléphone.
        if left && in_bar && finger.is_none() && !bar_hold {
            bar_hold = true;
            bar_press = over;
        }
        if !left {
            bar_hold = false;
            if let Some(a) = bar_press.take() {
                if over == Some(a) && bar_st.busy.is_none() {
                    match a {
                        bar::BarAct::Home => {
                            *alive.lock().unwrap() = false;
                            let _ = s.shutdown(std::net::Shutdown::Both);
                            return Ok(End::Home);
                        }
                        bar::BarAct::IaOff if !bar_st.confirm_ia => {
                            bar_st.confirm_ia = true;
                            confirm_at = Some(Instant::now());
                        }
                        bar::BarAct::IaOff | bar::BarAct::Rescue => {
                            bar_st.confirm_ia = false;
                            confirm_at = None;
                            bar_st.busy = Some(a);
                            let cmd = if a == bar::BarAct::Rescue { home::Cmd::Rescue } else { home::Cmd::IaOff };
                            let (h, port, key, name, res) =
                                (link.host.clone(), link.port, link.key.clone(), link.name.clone(), cmd_res.clone());
                            log(if a == bar::BarAct::Rescue { "barre : récupérer l'écran" } else { "barre : couper l'IA" });
                            thread::spawn(move || {
                                let what = if a == bar::BarAct::Rescue { "écran récupéré" } else { "pilotage IA" };
                                let msg = match home::command(&h, port, &key, &name, cmd) {
                                    Ok(Some(l)) if !l.is_empty() => format!("{what} : {}", home::humanize(&l)),
                                    Ok(Some(_)) => format!("{what} : téléphone à mettre à jour"),
                                    Ok(None) => format!("{what} : PC non appairé"),
                                    Err(e) => format!("{what} : téléphone injoignable ({e})"),
                                };
                                log(&msg);
                                *res.lock().unwrap() = Some((a, msg));
                            });
                        }
                    }
                }
            }
        }
        // Doigt virtuel = bouton gauche : appui (sur l'image seulement), déplacements
        // (bornés à l'image), relâchement.
        let pos = raw
            .filter(|_| !in_bar || finger.is_some())
            .map(|p| view.to_dev((p.0, p.1.min(view.wh as f32 - 1.0))));
        let left = left && !bar_hold;
        match (left, finger, pos) {
            (true, None, Some(p)) => {
                let _ = ev_tx.send(Ev::Down(p.0, p.1));
                finger = Some(p);
            }
            (true, Some(f), Some(p)) if f != p => {
                let _ = ev_tx.send(Ev::Move(p.0, p.1));
                finger = Some(p);
            }
            (false, Some(_), _) => {
                let _ = ev_tx.send(Ev::Up);
                finger = None;
            }
            _ => {}
        }
        if let (Some((_, dy)), Some(p)) = (win.get_scroll_wheel(), pos) {
            if dy != 0.0 && finger.is_none() && !in_bar {
                let px = (dy.signum() * (dh as f32 / 8.0)) as i32;
                let _ = ev_tx.send(Ev::Scroll(p.0, p.1, px));
            }
        }
        let right = win.get_mouse_down(MouseButton::Right) && !in_bar;
        if right && !prev_r {
            let _ = ev_tx.send(Ev::Key(KEY_BACK, 0));
        }
        prev_r = right;
        let middle = win.get_mouse_down(MouseButton::Middle) && !in_bar;
        if middle && !prev_m {
            let _ = ev_tx.send(Ev::Key(KEY_HOMEPAGE, 0));
        }
        prev_m = middle;

        // Clavier : touches spéciales et raccourcis par code, texte par caractères.
        let ctrl = win.is_key_down(Key::LeftCtrl) || win.is_key_down(Key::RightCtrl);
        let alt = win.is_key_down(Key::LeftAlt) || win.is_key_down(Key::RightAlt);
        let shift = win.is_key_down(Key::LeftShift) || win.is_key_down(Key::RightShift);
        let altgr = ctrl && alt; // AltGr = Ctrl+Alt sous Windows : c'est du texte
        for k in win.get_keys_pressed(KeyRepeat::Yes) {
            let mods = (shift as u32 * MOD_SHIFT) | (ctrl as u32 * MOD_CTRL) | (alt as u32 * MOD_ALT);
            if let Some(code) = special_key(k) {
                let _ = ev_tx.send(Ev::Key(code, if altgr { 0 } else { mods }));
            } else if (ctrl || alt) && !altgr {
                if let Some(code) = letter_key(k) {
                    // Ctrl+V : on envoie d'abord le presse-papiers du PC (même s'il a été
                    // copié avant l'ouverture de la fenêtre), puis la touche (méthode scrcpy).
                    if k == Key::V && ctrl {
                        if let Some(t) = clip.current() {
                            let _ = ev_tx.send(Ev::Clip(t));
                        }
                    }
                    let _ = ev_tx.send(Ev::Key(code, mods));
                }
            }
        }
        let typed: String = ch_rx.try_iter().collect();
        if !typed.is_empty() && !((ctrl || alt) && !altgr) {
            let _ = ev_tx.send(Ev::Text(typed));
        }

        // Nouvelle image ou fenêtre redimensionnée : on recalcule l'affichage.
        let (ww, wh) = win.get_size();
        let ph = wh.saturating_sub(bar::BAR_H).max(1);
        let resized = (ww, ph) != (view.ww, view.wh);
        if resized {
            view = View::new(dw, dh, ww, ph);
            buf = vec![0u32; view.ww * (view.wh + bar::BAR_H)];
            pbuf = vec![0u32; view.ww * view.wh];
            bar_drawn = None;
        }
        let fresh = shown.lock().unwrap().take();
        let got = fresh.is_some();
        if got {
            last = fresh;
        }
        if resized || got {
            if let Some(f) = last.as_ref() {
                view.render(f, &mut pbuf);
            }
            let n = (view.ww * view.wh).min(pbuf.len());
            buf[..n].copy_from_slice(&pbuf[..n]);
        }
        // Barre : redessinée seulement quand son état ou la largeur change.
        if bar_drawn.as_ref() != Some(&(bar_st.clone(), view.ww)) {
            let b = bar::draw(fonts, view.ww, &bar_st);
            let off = view.ww * view.wh;
            buf[off..off + b.len()].copy_from_slice(&b);
            bar_drawn = Some((bar_st.clone(), view.ww));
        }
        let st = stats.lock().unwrap().clone();
        if st != title && !st.is_empty() {
            win.set_title(&format!("PurpleOps — {st}"));
            title = st;
        }
        win.update_with_buffer(&buf, view.ww, view.wh + bar::BAR_H).map_err(|e| err(&format!("maj fenêtre : {e}")))?;
    }
    *alive.lock().unwrap() = false;
    let _ = s.shutdown(std::net::Shutdown::Both);
    Ok(End::Closed)
}

/// Messages du téléphone : u8 type + u32 taille + contenu.
/// 1 = image H.264 complète (décodée, réduite, publiée) ; 2 = presse-papiers.
fn recv_loop(
    mut s: TcpStream,
    shown: Shown,
    stats: Arc<Mutex<String>>,
    clip: Sender<String>,
    seen: Arc<Mutex<Instant>>,
    pulse: Arc<AtomicBool>,
) -> io::Result<()> {
    let mut dec = Decoder::new().map_err(|e| err(&format!("décodeur H.264 : {e}")))?;
    let mut msg: Vec<u8> = Vec::new();
    let (mut frames, mut errors, mut bytes, mut dec_time) = (0u32, 0u32, 0usize, Duration::ZERO);
    let mut since = Instant::now();
    let mut phone_state = String::new();
    loop {
        let mut head = [0u8; 5];
        s.read_exact(&mut head)?;
        let len = u32::from_be_bytes([head[1], head[2], head[3], head[4]]) as usize;
        if len > MAX_MSG {
            return Err(err("message annoncé trop grand"));
        }
        msg.resize(len, 0);
        s.read_exact(&mut msg)?;
        bytes += len + 5;
        *seen.lock().unwrap() = Instant::now();

        match head[0] {
            1 => {
                let t0 = Instant::now();
                match dec.decode(&msg) {
                    Ok(Some(yuv)) => {
                        let (w, h) = yuv.dimensions();
                        // Tampon recyclé : on reprend celui de l'image que l'affichage n'a pas prise.
                        let mut rgb = shown.lock().unwrap().take().map(|f| f.rgb).unwrap_or_default();
                        rgb.resize(w * h * 3, 0);
                        yuv.write_rgb8(&mut rgb);
                        *shown.lock().unwrap() = Some(Frame { w, h, rgb });
                        frames += 1;
                    }
                    Ok(None) => {}
                    Err(_) => errors += 1,
                }
                dec_time += t0.elapsed();
            }
            2 => {
                let _ = clip.send(String::from_utf8_lossy(&msg).into_owned());
            }
            3 => {
                // État envoyé par le téléphone (ex. « screenrecord échoue : … ») ; vide = résolu.
                let t = String::from_utf8_lossy(&msg).into_owned();
                if !t.is_empty() {
                    log(&format!("téléphone : {t}"));
                }
                phone_state = t;
            }
            // Signal de vie du téléphone (toutes les 2 s) : son absence = image perdue.
            4 => pulse.store(true, Ordering::SeqCst),
            _ => {} // type inconnu : ignoré (compatibilité future)
        }

        if since.elapsed() >= Duration::from_secs(1) {
            let secs = since.elapsed().as_secs_f64();
            let mut line = format!(
                "{:.0} img/s · {:.1} Mbit/s · décodage {:.1} ms",
                frames as f64 / secs,
                bytes as f64 * 8.0 / secs / 1e6,
                if frames > 0 { dec_time.as_secs_f64() * 1000.0 / frames as f64 } else { 0.0 }
            );
            if errors > 0 {
                line += &format!(" · {errors} erreurs");
            }
            if !phone_state.is_empty() {
                line = format!("téléphone : {phone_state}");
            }
            *stats.lock().unwrap() = line;
            (frames, errors, bytes, dec_time) = (0, 0, 0, Duration::ZERO);
            since = Instant::now();
        }
    }
}

/// Synchronisation du presse-papiers Windows, sans écho : on retient le numéro de
/// séquence après chaque écriture venue du téléphone.
struct ClipSync {
    seq: u32,
    last_check: Instant,
}

impl ClipSync {
    fn new() -> Self {
        ClipSync { seq: clipboard::sequence(), last_check: Instant::now() }
    }

    fn apply_phone(&mut self, text: &str) {
        if clipboard::get().as_deref() != Some(text) && clipboard::set(text) {
            self.seq = clipboard::sequence();
        }
    }

    /// Contenu actuel du presse-papiers du PC (pour Ctrl+V).
    fn current(&mut self) -> Option<String> {
        self.seq = clipboard::sequence();
        clipboard::get().filter(|t| !t.is_empty() && t.len() < 1 << 20)
    }

    /// Texte copié sur le PC depuis la dernière fois (vérifié toutes les 150 ms).
    fn pc_changed(&mut self) -> Option<String> {
        if self.last_check.elapsed() < Duration::from_millis(150) {
            return None;
        }
        self.last_check = Instant::now();
        let s = clipboard::sequence();
        if s == self.seq {
            return None;
        }
        self.seq = s;
        clipboard::get().filter(|t| !t.is_empty() && t.len() < 1 << 20)
    }
}

/// Presse-papiers Windows (texte Unicode), API Win32 directe.
#[cfg(any(windows, winapi_check))]
mod clipboard {
    use std::ffi::c_void;
    type H = *mut c_void;
    const CF_UNICODETEXT: u32 = 13;
    const GMEM_MOVEABLE: u32 = 0x2;

    #[link(name = "user32")]
    extern "system" {
        fn OpenClipboard(owner: H) -> i32;
        fn CloseClipboard() -> i32;
        fn EmptyClipboard() -> i32;
        fn GetClipboardData(fmt: u32) -> H;
        fn SetClipboardData(fmt: u32, mem: H) -> H;
        fn GetClipboardSequenceNumber() -> u32;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GlobalAlloc(flags: u32, bytes: usize) -> H;
        fn GlobalLock(mem: H) -> *mut c_void;
        fn GlobalUnlock(mem: H) -> i32;
        fn GlobalFree(mem: H) -> H;
    }

    fn open() -> bool {
        for _ in 0..10 {
            if unsafe { OpenClipboard(std::ptr::null_mut()) } != 0 {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        false
    }

    pub fn sequence() -> u32 {
        unsafe { GetClipboardSequenceNumber() }
    }

    pub fn get() -> Option<String> {
        if !open() {
            return None;
        }
        let r = unsafe {
            let h = GetClipboardData(CF_UNICODETEXT);
            if h.is_null() {
                None
            } else {
                let p = GlobalLock(h) as *const u16;
                if p.is_null() {
                    None
                } else {
                    let mut n = 0;
                    while *p.add(n) != 0 {
                        n += 1;
                    }
                    let s = String::from_utf16_lossy(std::slice::from_raw_parts(p, n));
                    GlobalUnlock(h);
                    Some(s)
                }
            }
        };
        unsafe { CloseClipboard() };
        r
    }

    pub fn set(text: &str) -> bool {
        let w: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        if !open() {
            return false;
        }
        let ok = unsafe {
            EmptyClipboard();
            let h = GlobalAlloc(GMEM_MOVEABLE, w.len() * 2);
            let p = if h.is_null() { std::ptr::null_mut() } else { GlobalLock(h) as *mut u16 };
            if p.is_null() {
                false
            } else {
                std::ptr::copy_nonoverlapping(w.as_ptr(), p, w.len());
                GlobalUnlock(h);
                if SetClipboardData(CF_UNICODETEXT, h).is_null() {
                    GlobalFree(h);
                    false
                } else {
                    true // la mémoire appartient désormais au presse-papiers
                }
            }
        };
        unsafe { CloseClipboard() };
        ok
    }
}

#[cfg(not(any(windows, winapi_check)))]
mod clipboard {
    pub fn sequence() -> u32 {
        0
    }
    pub fn get() -> Option<String> {
        None
    }
    pub fn set(_: &str) -> bool {
        false
    }
}

/// Touches spéciales PC -> codes Linux.
fn special_key(k: Key) -> Option<u32> {
    Some(match k {
        Key::Escape => KEY_BACK,
        Key::Backspace => 14,
        Key::Tab => 15,
        Key::Enter | Key::NumPadEnter => 28,
        Key::Delete => 111,
        Key::Home => 102,
        Key::End => 107,
        Key::PageUp => 104,
        Key::PageDown => 109,
        Key::Up => 103,
        Key::Down => 108,
        Key::Left => 105,
        Key::Right => 106,
        _ => return None,
    })
}

/// Lettres pour les raccourcis Ctrl/Alt (Ctrl+A, Ctrl+C…), disposition US côté téléphone.
fn letter_key(k: Key) -> Option<u32> {
    use Key::*;
    let l = [
        (A, 30), (B, 48), (C, 46), (D, 32), (E, 18), (F, 33), (G, 34), (H, 35), (I, 23), (J, 36), (K, 37),
        (L, 38), (M, 50), (N, 49), (O, 24), (P, 25), (Q, 16), (R, 19), (S, 31), (T, 20), (U, 22), (V, 47),
        (W, 17), (X, 45), (Y, 21), (Z, 44),
    ];
    l.iter().find(|(key, _)| *key == k).map(|(_, c)| *c)
}

fn app_dir() -> PathBuf {
    std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(".")).join("PurpleOps")
}

/// Dernier hôte connecté avec succès (mémorisé), pour le sans-fil par défaut.
fn load_last_host() -> Option<String> {
    std::fs::read_to_string(app_dir().join("host.txt"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn save_last_host(host: &str) {
    let _ = std::fs::create_dir_all(app_dir());
    let _ = std::fs::write(app_dir().join("host.txt"), host);
}

/// Journal simple (la fenêtre n'a pas de console).
fn log(msg: &str) {
    let _ = std::fs::create_dir_all(app_dir());
    let path = app_dir().join("screenview.log");
    let new = !path.exists();
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        if new {
            let _ = f.write_all(b"\xEF\xBB\xBF"); // BOM : PowerShell 5 lit alors l'UTF-8 correctement
        }
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        let _ = writeln!(f, "{t} {msg}");
    }
}

/// Clé d'identification de ce PC (64 hex), créée au premier lancement.
fn load_or_create_key() -> io::Result<String> {
    let path = app_dir().join("screenview.key");
    if let Ok(k) = std::fs::read_to_string(&path) {
        let k = k.trim().to_string();
        if k.len() == 64 && k.chars().all(|c| c.is_ascii_hexdigit()) {
            return Ok(k);
        }
    }
    std::fs::create_dir_all(app_dir())?;
    let k: String = random32()?.iter().map(|b| format!("{b:02x}")).collect();
    std::fs::write(&path, &k)?;
    Ok(k)
}

#[cfg(windows)]
fn random32() -> io::Result<[u8; 32]> {
    #[link(name = "bcrypt")]
    extern "system" {
        fn BCryptGenRandom(alg: *mut std::ffi::c_void, buf: *mut u8, len: u32, flags: u32) -> i32;
    }
    let mut b = [0u8; 32];
    // BCRYPT_USE_SYSTEM_PREFERRED_RNG = 2
    if unsafe { BCryptGenRandom(std::ptr::null_mut(), b.as_mut_ptr(), 32, 2) } != 0 {
        return Err(err("générateur aléatoire Windows indisponible"));
    }
    Ok(b)
}

#[cfg(not(windows))]
fn random32() -> io::Result<[u8; 32]> {
    let mut b = [0u8; 32];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut b)?;
    Ok(b)
}

/// PowerShell sans fenêtre ; renvoie sa sortie.
fn powershell(script: &str) -> Option<String> {
    let mut cmd = std::process::Command::new("powershell");
    cmd.args(["-NoProfile", "-NonInteractive", "-Command", script]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let out = cmd.output().ok()?;
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

const NCM_FILTER: &str = "Where-Object { $_.InterfaceDescription -like '*NCM*' -or $_.InterfaceDescription -like '*NDIS*' }";

/// Adresse du téléphone = passerelle que son DHCP a donnée à la carte UsbNcm.
fn find_phone() -> Option<String> {
    let s = powershell(&format!(
        "(Get-NetIPConfiguration | {NCM_FILTER} | Select-Object -First 1).IPv4DefaultGateway.NextHop"
    ))?;
    s.parse::<std::net::Ipv4Addr>().ok().map(|ip| ip.to_string())
}

const TASK_NAME: &str = "PurpleOps - telephone USB en derniere priorite reseau";

/// Le partage de connexion d'Android donne aussi au PC une route Internet par le
/// téléphone, et Windows préfère cette carte « filaire » au Wi-Fi. Régler la
/// métrique une fois ne suffit pas : Windows la perd (redémarrage, nouvelle carte),
/// et le PC perdait Internet quand le téléphone passait sur le Wi-Fi de la Nikon.
///
/// Correction permanente : une tâche planifiée (compte SYSTEM) remet la carte du
/// téléphone en dernière priorité (métrique 5000) à chaque connexion réseau
/// (journal NetworkProfile, événement 10000) et au démarrage. Une confirmation
/// administrateur, une seule fois ; ensuite plus rien à faire.
fn fix_route_priority() {
    let metric = || -> u32 {
        powershell(&format!(
            "(Get-NetAdapter | {NCM_FILTER} | Get-NetIPInterface -AddressFamily IPv4 | Select-Object -First 1).InterfaceMetric"
        ))
        .and_then(|s| s.parse().ok())
        .unwrap_or(0)
    };
    // Laisse le temps à la tâche (si elle est installée) d'agir sur une carte qui vient d'apparaître.
    thread::sleep(Duration::from_secs(10));
    let m = metric();
    let task = powershell(&format!(
        "if (Get-ScheduledTask -TaskName '{TASK_NAME}' -ErrorAction SilentlyContinue) {{ 'oui' }} else {{ 'non' }}"
    ));
    // Tâche absente = rien ne réappliquera le réglage après un redémarrage, même si
    // la métrique est bonne maintenant (réglée à la main) : on l'installe quand même.
    if m >= 1000 && task.as_deref() != Some("non") {
        return;
    }
    log(&format!("métrique {m}, tâche planifiée : {} — installation", task.as_deref().unwrap_or("?")));
    // ActiveStore (immédiat) ET PersistentStore (survit au redémarrage) : seul le
    // premier était modifié, d'où le retour de la carte du téléphone au démarrage.
    let set = b64_utf16(&format!(
        "Get-NetAdapter | {NCM_FILTER} | ForEach-Object {{ \
         Set-NetIPInterface -InterfaceIndex $_.ifIndex -InterfaceMetric 5000; \
         Set-NetIPInterface -InterfaceAlias $_.Name -PolicyStore PersistentStore -InterfaceMetric 5000 -ErrorAction SilentlyContinue }}"
    ));
    let install = format!(
        r#"$ErrorActionPreference = 'Stop'
$a = New-ScheduledTaskAction -Execute 'powershell.exe' -Argument '-NoProfile -WindowStyle Hidden -EncodedCommand {set}'
$c = Get-CimClass -Namespace Root/Microsoft/Windows/TaskScheduler -ClassName MSFT_TaskEventTrigger
$e = New-CimInstance -CimClass $c -ClientOnly
$e.Enabled = $true
$e.Subscription = '<QueryList><Query Id="0" Path="Microsoft-Windows-NetworkProfile/Operational"><Select Path="Microsoft-Windows-NetworkProfile/Operational">*[System[(EventID=10000)]]</Select></Query></QueryList>'
$b = New-ScheduledTaskTrigger -AtStartup
$p = New-ScheduledTaskPrincipal -UserId 'SYSTEM' -LogonType ServiceAccount -RunLevel Highest
$s = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -ExecutionTimeLimit (New-TimeSpan -Minutes 2)
Register-ScheduledTask -TaskName '{TASK_NAME}' -Action $a -Trigger @($e, $b) -Principal $p -Settings $s -Force | Out-Null
& powershell.exe -NoProfile -EncodedCommand {set}"#
    );
    if !run_elevated("powershell.exe", &format!("-NoProfile -WindowStyle Hidden -EncodedCommand {}", b64_utf16(&install))) {
        log("élévation refusée ou impossible : la carte du téléphone reste prioritaire");
        return;
    }
    for _ in 0..15 {
        thread::sleep(Duration::from_secs(2));
        let m = metric();
        if m >= 1000 {
            log(&format!("tâche « {TASK_NAME} » installée, métrique {m} : Internet passe par le Wi-Fi"));
            return;
        }
    }
    log("priorité réseau : réglage non constaté après 30 s (voir le Planificateur de tâches)");
}

/// Lance un programme en administrateur (fenêtre de confirmation Windows).
#[cfg(windows)]
fn run_elevated(file: &str, params: &str) -> bool {
    #[link(name = "shell32")]
    extern "system" {
        fn ShellExecuteW(
            hwnd: *mut std::ffi::c_void,
            op: *const u16,
            file: *const u16,
            params: *const u16,
            dir: *const u16,
            show: i32,
        ) -> isize;
    }
    let w = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
    let (op, f, p) = (w("runas"), w(file), w(params));
    // SW_HIDE = 0 ; > 32 = succès (sinon : refus de l'utilisateur, erreur…)
    unsafe { ShellExecuteW(std::ptr::null_mut(), op.as_ptr(), f.as_ptr(), p.as_ptr(), std::ptr::null(), 0) > 32 }
}

#[cfg(not(windows))]
fn run_elevated(_file: &str, _params: &str) -> bool {
    false
}

/// Base64 d'un texte en UTF-16LE (format de -EncodedCommand).
fn b64_utf16(s: &str) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let d: Vec<u8> = s.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
    let mut o = String::new();
    for c in d.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            o.push(if i <= c.len() { T[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    o
}

/// Icône PurpleOps (ressource id 1 de l'exécutable, voir build.rs) sur la fenêtre :
/// barre de titre (petite) et Alt+Tab / barre des tâches (grande).
#[cfg(windows)]
fn set_window_icon(win: &Window) {
    use std::ffi::c_void;
    #[link(name = "user32")]
    extern "system" {
        fn LoadImageW(inst: *mut c_void, name: *const u16, kind: u32, cx: i32, cy: i32, flags: u32) -> *mut c_void;
        fn GetSystemMetrics(index: i32) -> i32;
        fn SendMessageW(hwnd: *mut c_void, msg: u32, wparam: usize, lparam: isize) -> isize;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetModuleHandleW(name: *const u16) -> *mut c_void;
    }
    const IMAGE_ICON: u32 = 1;
    const WM_SETICON: u32 = 0x0080;
    const ICON_SMALL: usize = 0;
    const ICON_BIG: usize = 1;
    const SM_CXICON: i32 = 11;
    const SM_CXSMICON: i32 = 49;
    unsafe {
        let hwnd = win.get_window_handle();
        let inst = GetModuleHandleW(std::ptr::null());
        let id = 1usize as *const u16; // MAKEINTRESOURCEW(1)
        for (which, metric) in [(ICON_BIG, SM_CXICON), (ICON_SMALL, SM_CXSMICON)] {
            let px = GetSystemMetrics(metric);
            let icon = LoadImageW(inst, id, IMAGE_ICON, px, px, 0);
            if !icon.is_null() {
                SendMessageW(hwnd, WM_SETICON, which, icon as isize);
            }
        }
    }
}

#[cfg(not(windows))]
fn set_window_icon(_win: &Window) {}

#[cfg(windows)]
fn message_box(text: &str) {
    #[link(name = "user32")]
    extern "system" {
        fn MessageBoxW(hwnd: *mut std::ffi::c_void, text: *const u16, caption: *const u16, kind: u32) -> i32;
    }
    let t: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let c: Vec<u16> = "PurpleOps".encode_utf16().chain(std::iter::once(0)).collect();
    unsafe { MessageBoxW(std::ptr::null_mut(), t.as_ptr(), c.as_ptr(), 0x10) };
}

#[cfg(not(windows))]
fn message_box(text: &str) {
    eprintln!("{text}");
}

fn read_u32(s: &mut TcpStream) -> io::Result<u32> {
    let mut b = [0u8; 4];
    s.read_exact(&mut b)?;
    Ok(u32::from_be_bytes(b))
}

fn err(msg: &str) -> io::Error {
    io::Error::other(msg.to_string())
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn view_letterbox_and_mapping() {
        let (iw, ih) = View::initial(1080, 2400);
        assert_eq!(ih, MAX_WIN_H);
        let v = View::new(1080, 2400, iw, ih);
        assert_eq!((v.x0, v.y0), (0, 0));
        assert_eq!(v.to_dev((0.0, 0.0)), (0, 0));
        assert_eq!(v.to_dev((v.ww as f32, v.wh as f32)), (1079, 2399));
        // Fenêtre élargie : bandes noires à gauche/droite, mapping décalé.
        let v = View::new(1080, 2400, 1000, 960);
        assert_eq!((v.fw, v.fh), (432, 960));
        assert_eq!(v.x0, 284);
        assert_eq!(v.to_dev((284.0, 480.0)), (0, 1200));
    }

    #[test]
    fn box_filter_averages() {
        // 4x2 : blanc | noir en colonnes de 2 -> réduit en 2x1 : blanc, noir.
        let mut rgb = vec![0u8; 4 * 2 * 3];
        for y in 0..2 {
            for x in 0..2 {
                rgb[(y * 4 + x) * 3..][..3].copy_from_slice(&[255, 255, 255]);
            }
        }
        let f = Frame { w: 4, h: 2, rgb };
        let v = View { dw: 4, dh: 2, ww: 2, wh: 1, x0: 0, y0: 0, fw: 2, fh: 1 };
        let mut out = Vec::new();
        v.render(&f, &mut out);
        assert_eq!(out, vec![0xFFFFFF, 0x000000]);
        // 4x2 -> 1x1 : moyenne exacte (moitié blanc) = gris 127.
        let v = View { dw: 4, dh: 2, ww: 1, wh: 1, x0: 0, y0: 0, fw: 1, fh: 1 };
        v.render(&f, &mut out);
        assert_eq!(out, vec![0x7F7F7F]);
    }

    #[test]
    fn events_encode() {
        assert_eq!(Ev::Up.encode(), vec![0x12]);
        assert_eq!(Ev::Down(1, 2).encode(), vec![0x10, 0, 0, 0, 1, 0, 0, 0, 2]);
        assert_eq!(Ev::Clip("é".into()).encode(), vec![0x22, 0, 0, 0, 2, 0xc3, 0xa9]);
        assert_eq!(Ev::Scroll(0, 0, -1).encode()[9..], [0xff, 0xff, 0xff, 0xff]);
    }

    #[test]
    fn encoded_command() {
        // "a" en UTF-16LE = 61 00 -> "YQA="
        assert_eq!(b64_utf16("a"), "YQA=");
    }
}

#[cfg(test)]
mod perf {
    use super::*;

    /// cargo test --release -- --ignored --nocapture render_cost
    #[test]
    #[ignore]
    fn render_cost() {
        let f = Frame { w: 1080, h: 2400, rgb: (0..1080 * 2400 * 3).map(|i| (i * 7 % 251) as u8).collect() };
        for (ww, wh) in [(432, 960), (1080, 1400)] {
            let v = View::new(1080, 2400, ww, wh);
            let mut out = Vec::new();
            let t = Instant::now();
            for _ in 0..50 {
                v.render(&f, &mut out);
            }
            println!("fenêtre {ww}x{wh} : {:.2} ms par image", t.elapsed().as_secs_f64() * 1000.0 / 50.0);
        }
    }
}
