# install-pc-power.ps1 — rend le PC portable éteignable depuis PurpleOps (via wol-pi).
# À lancer dans un PowerShell ADMINISTRATEUR :  .\install-pc-power.ps1
# (la clé publique de wol-pi est lue sur le Pi par `ssh f4blox@wol-pi`, ou passée par -PiKey)
#
# - installe et démarre le serveur OpenSSH de Windows (démarrage automatique) ;
# - mots de passe refusés en SSH : clé seulement ;
# - pare-feu : port 22 ouvert à wol-pi SEUL (100.117.55.112, son IP Tailscale) ;
# - la clé de wol-pi ne peut lancer QUE pc-power.ps1 (off | cancel | status) ;
# - déclare le PC sur le Pi : session SSH interactive « sudo purpleops-keys pc … ».
#
# 'Continue' : sous PowerShell 5.1, une ligne écrite sur stderr par un programme natif
# serait fatale en 'Stop'. Les cmdlets critiques ont -ErrorAction Stop, les programmes
# natifs sont vérifiés un par un.
param([string]$PiKey)
$ErrorActionPreference = 'Continue'
$PiIp = '100.117.55.112'
$Admin = "f4blox@$PiIp"

if (-not ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole(
        [Security.Principal.WindowsBuiltInRole]::Administrator)) { Write-Host 'Lancer PowerShell en administrateur.'; return }
if (-not $PiKey) { $PiKey = "$(ssh $Admin 'cat /usr/local/share/wol-pi/power_ed25519.pub' 2>$null)".Trim() }
if ($PiKey -notmatch '^ssh-ed25519 [A-Za-z0-9+/=]+ wol-pi-power$') { Write-Host "Cle de wol-pi non lue ou invalide : « $PiKey »"; return }

# 1. Serveur OpenSSH
$cap = Get-WindowsCapability -Online -Name 'OpenSSH.Server*' -ErrorAction Stop
if ($cap.State -ne 'Installed') { Add-WindowsCapability -Online -Name $cap.Name -ErrorAction Stop | Out-Null }
Set-Service sshd -StartupType Automatic -ErrorAction Stop
Start-Service sshd -ErrorAction Stop   # crée C:\ProgramData\ssh et les clés d'hôte au 1er démarrage

# 2. Script et journal
New-Item -ItemType Directory -Force C:\ProgramData\PurpleOps -ErrorAction Stop | Out-Null
Copy-Item -Force (Join-Path $PSScriptRoot 'pc-power.ps1') C:\ProgramData\PurpleOps\pc-power.ps1 -ErrorAction Stop
# SID et non noms : Windows français = « Administrateurs », « Utilisateurs »
icacls C:\ProgramData\PurpleOps /inheritance:r /grant '*S-1-5-32-544:(OI)(CI)F' '*S-1-5-18:(OI)(CI)F' '*S-1-5-32-545:(OI)(CI)RX' | Out-Null
if ($LASTEXITCODE) { Write-Host 'icacls (dossier) en echec'; return }
if (-not [Diagnostics.EventLog]::SourceExists('PurpleOps')) { New-EventLog -LogName Application -Source PurpleOps }

# 3. Clé de wol-pi, en commande imposée (compte administrateur → fichier commun des admins)
$cmd = 'powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -File C:\ProgramData\PurpleOps\pc-power.ps1'
$line = "restrict,from=`"$PiIp`",command=`"$cmd`" $PiKey"
$ak = 'C:\ProgramData\ssh\administrators_authorized_keys'
$old = if (Test-Path $ak) { @(Get-Content $ak | Where-Object { $_ -notmatch 'wol-pi-power$' }) } else { @() }
Set-Content -Path $ak -Value (@($old) + $line) -Encoding ascii -ErrorAction Stop
icacls $ak /inheritance:r /grant '*S-1-5-32-544:F' '*S-1-5-18:F' | Out-Null
if ($LASTEXITCODE) { Write-Host 'icacls (administrators_authorized_keys) en echec'; return }

# 4. sshd : clé seulement (sur un tableau, -match FILTRE : on teste le résultat vide)
$cfg = 'C:\ProgramData\ssh\sshd_config'
$c = Get-Content $cfg -ErrorAction Stop
if (-not ($c -match '^PasswordAuthentication no')) {
    $c = $c -replace '^#?PasswordAuthentication .*', 'PasswordAuthentication no'
    if (-not ($c -match '^PasswordAuthentication no')) { $c = @('PasswordAuthentication no') + $c }
    Set-Content -Path $cfg -Value $c -Encoding ascii -ErrorAction Stop
}
Restart-Service sshd -ErrorAction Stop

# 5. Pare-feu : 22 ouvert à wol-pi seul
$r = Get-NetFirewallRule -Name 'OpenSSH-Server-In-TCP' -ErrorAction SilentlyContinue
if (-not $r) { New-NetFirewallRule -Name 'OpenSSH-Server-In-TCP' -DisplayName 'OpenSSH Server (sshd)' -Direction Inbound -Protocol TCP -LocalPort 22 -Action Allow -ErrorAction Stop | Out-Null }
Set-NetFirewallRule -Name 'OpenSSH-Server-In-TCP' -RemoteAddress $PiIp -Profile Any -Enabled True -ErrorAction Stop

# 6. Déclaration sur le Pi (session interactive : mot de passe sudo du Pi)
$ip = "$(& "$env:ProgramFiles\Tailscale\tailscale.exe" ip -4 | Select-Object -First 1)".Trim()
if ($ip -notmatch '^100\.\d+\.\d+\.\d+$') { Write-Host "IP Tailscale de ce PC introuvable ($ip)"; return }
Write-Host ''
Write-Host "Empreinte de la cle d'hote du PC (a comparer avec celle que le Pi va afficher) :"
& "$env:SystemRoot\System32\OpenSSH\ssh-keygen.exe" -lf C:\ProgramData\ssh\ssh_host_ed25519_key.pub
Write-Host ''
Write-Host '=== Session vers le Pi : tape le mot de passe sudo du Pi.'
ssh -t $Admin "sudo purpleops-keys pc $ip '$env:USERNAME'"
