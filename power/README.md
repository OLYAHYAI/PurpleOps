# Extinction pilotée depuis PurpleOps (wol-pi orchestre)

Le téléphone ne fait qu'**une demande** à wol-pi (SSH Tailscale, clé Keystore du
téléphone, commande imposée). C'est le **Pi** qui déroule la séquence, par le LAN,
dans une unité systemd : une coupure du téléphone, ou l'extinction de F4BLOX
(n8n, subnet router), n'interrompt rien. n8n n'est pas utilisé : il s'éteint avec F4BLOX.

```
PurpleOps ──SSH tailnet──▶ wol-pi : power-request ─sudo─▶ power-node (systemd-run)
                                         │ SSH LAN, clé du Pi, commandes imposées
                                         ├─▶ proxmox / pve / F4BLOX : node-power guests | host | cancel
                                         └─▶ PBS : pbs-power off | cancel   (+ pbs-idle-shutdown.timer)
```

| Machine | Règle |
|---|---|
| Nœud Proxmox | `pct shutdown` / `qm shutdown` de chaque invité en marche, **un par un**, ordre inverse du démarrage (Wazuh `order=1` en dernier). Puis `shutdown -h +1` (pas `now`). Aucun arrêt forcé sans décision dans l'appli. |
| Tout le cluster | PBS d'abord ; invités de proxmox et pve en parallèle ; puis ceux de F4BLOX (SOC en dernier) ; puis `shutdown -h +1` envoyé aux 3 nœuds à quelques secondes d'écart. La minute de délai laisse programmer tous les nœuds avant la perte du quorum, et permet d'annuler. |
| PBS | Aucune tâche active (sauvegarde, restauration, GC, prune, verify, sync) ni scrub ZFS → `shutdown -h now`. Sinon `pbs-idle-shutdown.timer` vérifie **chaque minute** et éteint après 2 min d'inactivité consécutives (abandon après 12 h). |
| wol-pi | `shutdown -h now`, refusé si une extinction est en cours. Ensuite, **plus aucun réveil possible** avant de rallumer le Pi à la main. |

## 1. wol-pi

```bash
# Compte dédié, sans mot de passe, distinct de `wol` (réveil)
sudo useradd --system --create-home --shell /bin/bash power
sudo install -o root -g root -m 0755 power-request /usr/local/bin/power-request
sudo install -o root -g root -m 0755 power-node    /usr/local/sbin/power-node
echo 'power ALL=(root) NOPASSWD: /usr/local/sbin/power-node' | sudo tee /etc/sudoers.d/power
sudo chmod 0440 /etc/sudoers.d/power && sudo visudo -c
# sshd : ajouter power à AllowUsers (00-hardening.conf), puis
sudo sshd -t && sudo systemctl reload ssh

# Clé du Pi vers les machines
sudo install -d -m 0700 /etc/wol-pi
sudo ssh-keygen -t ed25519 -N '' -C wol-pi-power -f /etc/wol-pi/power_ed25519
sudo cat /etc/wol-pi/power_ed25519.pub
```
La ligne du téléphone (`purpleops-power`) se copie depuis **Réglages › wol-pi ›
Afficher les lignes authorized_keys** et se colle dans `/home/power/.ssh/authorized_keys`
(`power:power`, 0600, dossier 0700).

Clés d'hôte épinglées (vérifier chaque empreinte sur la console du nœud :
`ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub`) :
```bash
for ip in 10.10.10.242 10.10.10.232 10.10.10.252 10.10.10.222; do ssh-keyscan -t ed25519 $ip; done \
  | sudo tee /etc/wol-pi/power_known_hosts >/dev/null
sudo ssh-keygen -lf /etc/wol-pi/power_known_hosts
```
Telegram (optionnel) : `/etc/wol-pi/power-telegram.env` (`root:root 0600`) avec
`BOT_TOKEN=…` et `CHAT_ID=6953547203`. ⚠️ Le Pi doit résoudre le DNS via pfSense
(10.10.10.253) et non Pi-hole (CT 105 sur F4BLOX), sinon la notification de fin
échoue quand F4BLOX est éteint.

## 2. Nœuds proxmox, pve, F4BLOX
Sur **chaque** nœud :
```bash
install -o root -g root -m 0755 node-power /usr/local/sbin/node-power
node-power status          # running=<n> quorate=1
```
Une seule fois (le fichier est partagé par le cluster) :
```bash
echo 'restrict,from="10.10.10.220",command="/usr/local/sbin/node-power" <contenu de power_ed25519.pub>' \
  >> /etc/pve/priv/authorized_keys
```
Ordre de démarrage recommandé (= ordre d'arrêt inversé) : `pct set 410 --startup order=1`,
puis 105 pihole, 109 n8n, 122 paperclip, 420 velociraptor ; services de confort sans ordre
(arrêtés en premier).

## 3. PBS (BU, 10.10.10.222)
```bash
apt install -y jq
install -o root -g root -m 0755 pbs-power /usr/local/sbin/pbs-power
install -m 0644 pbs-idle-shutdown.service pbs-idle-shutdown.timer /etc/systemd/system/
systemctl daemon-reload            # NE PAS « enable » le timer : démarré à la demande
echo 'restrict,from="10.10.10.220",command="/usr/local/sbin/pbs-power" <contenu de power_ed25519.pub>' \
  >> /root/.ssh/authorized_keys
```
Validation de la détection :
```bash
pbs-power status                                      # state=idle
proxmox-backup-manager garbage-collection start main
pbs-power status                                      # state=busy tasks=1 reasons=tasks
```

## 3 bis. PC portable (Windows, optionnel)
Extinction seule : `shutdown /s /t 60` (message à l'écran, annulable 1 min). Pas de réveil (Wi-Fi).
Le Pi le joint par son **IP Tailscale** (le PC n'est pas toujours à la maison).
1. Sur le Pi : `sudo cat /etc/wol-pi/power_ed25519.pub`.
2. Sur le PC, PowerShell **administrateur**, dans le dossier contenant `pc-power.ps1` et
   `install-pc-power.ps1` : `.\install-pc-power.ps1 -PiKey "ssh-ed25519 AAAA… wol-pi-power"`.
   Installe OpenSSH Server, clé seulement, pare-feu 22 ouvert à wol-pi seul, commande imposée.
3. Recopier sur le Pi la ligne affichée (`/etc/wol-pi/power-pc.env` : `PC_IP`, `PC_USER`), puis
   `ssh-keyscan -t ed25519 <PC_IP> | sudo tee -a /etc/wol-pi/power_known_hosts` (comparer l'empreinte).
4. L'appli affiche la carte « PC portable » dès que le Pi la connaît (`status`).

L'état des machines affiché par l'appli vient désormais du **Pi** (`status`, toutes les 2 min) avant la
sonde du téléphone : la sonde passe par Tailscale sur chaque nœud et donnait pve « éteint » quand son
Tailscale était hors ligne.

## 3 ter. Plusieurs appareils : `purpleops-keys` (wol-pi)
`sudo purpleops-keys add` puis coller UNE ligne (téléphone ou PC) : elle va au bon compte
(`wake-request` → `wol`, `power-request` → `power`). Les autres appareils sont **conservés** ;
seule l'ancienne ligne du même appareil (même `from=`) est remplacée (ré-appairage).
`sudo purpleops-keys list` : qui est autorisé. `sudo purpleops-keys remove <ip>` : appareil perdu.
Sauvegarde avant chaque changement dans `/var/backups/purpleops-keys/`.

## 3 quater. screenview.exe (page « Homelab »)
`install-pc-control.ps1` (PowerShell normal) : clé du PC `%APPDATA%\PurpleOps\wolpi_ed25519`,
clé d'hôte de wol-pi épinglée après comparaison, déclaration du PC sur le Pi par
`purpleops-keys add` (via `ssh f4blox@wol-pi`), test `status`. L'exe appelle `ssh.exe` de
Windows : `wol` pour Allumer, `power` pour Éteindre / Tout éteindre / suivi du job.

## 4. Tests depuis le Pi (avant l'appli)
```bash
sudo -u power SSH_ORIGINAL_COMMAND="status" /usr/local/bin/power-request
sudo ssh -i /etc/wol-pi/power_ed25519 -o UserKnownHostsFile=/etc/wol-pi/power_known_hosts root@10.10.10.242 status
sudo ssh -i /etc/wol-pi/power_ed25519 -o UserKnownHostsFile=/etc/wol-pi/power_known_hosts root@10.10.10.222 status
```
Premier test réel : **proxmox** (nœud GPU), puis pve, PBS, F4BLOX en dernier.

## 5. Audit Wazuh
- `wol-pi-power` (agent 034) : demande, job, décision, fin, extinction du Pi.
- `node-power` (agents des nœuds) : chaque invité arrêté, invité qui résiste, arrêt forcé, `shutdown +1`, annulation.
- `pbs-power` (agent 035) : extinction immédiate, différée, chaque vérification, abandon.
- Téléphone (agent 027) : `purpleops: cmd=poweroff <cible> result=<r>`.

Décodeurs et règles 100730-100739 / 100315 : `wazuh/` (à déployer avec la procédure
habituelle, après avoir capturé de vraies lignes pour les cas de test).

## Tests réalisés (30/11, hors homelab)
Faux `pct`/`qm`/`pvecm`/`shutdown`/`proxmox-backup-manager`/`zpool` :
- `node-power` : ordre d'arrêt (sans ordre → n8n `order=2` → Wazuh `order=1`), `host` refusé tant
  qu'un invité tourne, invité qui résiste → `result=resist`, `guests-force`, injection `host; reboot` rejetée ;
- `pbs-power` : GC en cours, scrub ZFS, fichier des tâches actives → `deferred` ; 2 vérifications
  inactives → extinction ; `check` refusé en SSH ;
- `power-node` : « tout éteindre » avec un invité qui résiste puis `force` (ordre des appels
  vérifié : F4BLOX après proxmox et pve, `host` après tous les invités), annulation dans la minute
  (→ `shutdown -c`), absence de décision (→ rien de forcé, rien d'éteint), verrou d'un job à la fois ;
- `power-request` : 14 entrées, dont `off pve;reboot`, `off $(id)`, `job ../../etc` → rejetées.
