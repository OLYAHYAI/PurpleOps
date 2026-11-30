# install-pc-power.ps1 — rend le PC portable éteignable depuis PurpleOps (via wol-pi).
# À lancer dans un PowerShell ADMINISTRATEUR, avec la clé publique de wol-pi :
#   .\install-pc-power.ps1 -PiKey "ssh-ed25519 AAAA… wol-pi-power"
#
# - installe et démarre le serveur OpenSSH de Windows (démarrage automatique) ;
# - mots de passe refusés en SSH : clé seulement ;
# - pare-feu : port 22 ouvert à wol-pi SEUL (100.117.55.112, son IP Tailscale) ;
# - la clé de wol-pi ne peut lancer QUE pc-power.ps1 (off | cancel | status).
param([Parameter(Mandatory)][string]$PiKey)
$ErrorActionPreference = 'Stop'
$PiIp = '100.117.55.112'

if (-not ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole(
        [Security.Principal.WindowsBuiltInRole]::Administrator)) { throw 'Lancer PowerShell en administrateur.' }
if ($PiKey -notmatch '^ssh-ed25519 [A-Za-z0-9+/=]+ wol-pi-power$') { throw 'Clé de wol-pi invalide.' }

# 1. Serveur OpenSSH
$cap = Get-WindowsCapability -Online -Name 'OpenSSH.Server*'
if ($cap.State -ne 'Installed') { Add-WindowsCapability -Online -Name $cap.Name | Out-Null }
Set-Service sshd -StartupType Automatic
Start-Service sshd   # crée C:\ProgramData\ssh et les clés d'hôte au 1er démarrage

# 2. Script et journal
New-Item -ItemType Directory -Force C:\ProgramData\PurpleOps | Out-Null
Copy-Item -Force (Join-Path $PSScriptRoot 'pc-power.ps1') C:\ProgramData\PurpleOps\pc-power.ps1
# SID et non noms : Windows français = « Administrateurs », « Utilisateurs »
icacls C:\ProgramData\PurpleOps /inheritance:r /grant '*S-1-5-32-544:(OI)(CI)F' '*S-1-5-18:(OI)(CI)F' '*S-1-5-32-545:(OI)(CI)RX' | Out-Null
if (-not [Diagnostics.EventLog]::SourceExists('PurpleOps')) { New-EventLog -LogName Application -Source PurpleOps }

# 3. Clé de wol-pi, en commande imposée (compte administrateur → fichier commun des admins)
$cmd = 'powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -File C:\ProgramData\PurpleOps\pc-power.ps1'
$line = "restrict,from=`"$PiIp`",command=`"$cmd`" $PiKey"
$ak = 'C:\ProgramData\ssh\administrators_authorized_keys'
$old = if (Test-Path $ak) { @(Get-Content $ak | Where-Object { $_ -notmatch 'wol-pi-power$' }) } else { @() }
Set-Content -Path $ak -Value (@($old) + $line) -Encoding ascii
icacls $ak /inheritance:r /grant '*S-1-5-32-544:F' '*S-1-5-18:F' | Out-Null

# 4. sshd : clé seulement
$cfg = 'C:\ProgramData\ssh\sshd_config'
$c = Get-Content $cfg
# (sur un tableau, -match FILTRE : on teste donc le résultat vide, pas -notmatch)
if (-not ($c -match '^PasswordAuthentication no')) {
    $c = $c -replace '^#?PasswordAuthentication .*', 'PasswordAuthentication no'
    if (-not ($c -match '^PasswordAuthentication no')) { $c = @('PasswordAuthentication no') + $c }
    Set-Content -Path $cfg -Value $c -Encoding ascii
}
Restart-Service sshd

# 5. Pare-feu : 22 ouvert à wol-pi seul
$r = Get-NetFirewallRule -Name 'OpenSSH-Server-In-TCP' -ErrorAction SilentlyContinue
if (-not $r) { New-NetFirewallRule -Name 'OpenSSH-Server-In-TCP' -DisplayName 'OpenSSH Server (sshd)' -Direction Inbound -Protocol TCP -LocalPort 22 -Action Allow | Out-Null }
Set-NetFirewallRule -Name 'OpenSSH-Server-In-TCP' -RemoteAddress $PiIp -Profile Any -Enabled True

# 6. Ce qu'il faut reporter sur wol-pi
$ip = & "$env:ProgramFiles\Tailscale\tailscale.exe" ip -4 2>$null | Select-Object -First 1
Write-Host ''
Write-Host '===== A COLLER SUR WOL-PI ====='
Write-Host "printf 'PC_IP=$ip\nPC_USER=$env:USERNAME\n' | sudo tee /etc/wol-pi/power-pc.env >/dev/null"
Write-Host "Empreinte de la cle d'hote du PC (a comparer cote Pi) :"
& "$env:SystemRoot\System32\OpenSSH\ssh-keygen.exe" -lf C:\ProgramData\ssh\ssh_host_ed25519_key.pub
