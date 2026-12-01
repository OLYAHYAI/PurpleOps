# install-pc-control.ps1 — autorise screenview.exe (page « Homelab ») à allumer et
# éteindre les serveurs via wol-pi. PowerShell NORMAL (pas administrateur).
#
# 1. crée la clé du PC : %APPDATA%\PurpleOps\wolpi_ed25519 (lisible par toi seul) ;
# 2. épingle la clé d'hôte de wol-pi (%APPDATA%\PurpleOps\wolpi_known_hosts), après
#    l'avoir comparée à celle que le Pi annonce par ta connexion SSH habituelle ;
# 3. déclare le PC sur le Pi (comptes wol = réveil, power = extinction) avec
#    `sudo purpleops-keys add`, limité à l'IP Tailscale de ce PC.
# Prérequis : `ssh f4blox@100.117.55.112` fonctionne déjà depuis ce PC.
$ErrorActionPreference = 'Stop'
$Pi = '100.117.55.112'
$Admin = "f4blox@$Pi"
$Dir = Join-Path $env:APPDATA 'PurpleOps'
$Key = Join-Path $Dir 'wolpi_ed25519'
$Known = Join-Path $Dir 'wolpi_known_hosts'
$Ssh = Join-Path $env:SystemRoot 'System32\OpenSSH'
New-Item -ItemType Directory -Force $Dir | Out-Null

# 1. Clé du PC (sans phrase de passe : screenview l'utilise sans interaction ; les
#    commandes imposées du Pi limitent ce qu'elle permet).
if (-not (Test-Path $Key)) {
    # Start-Process + chaîne d'arguments : `-N ""` arrive vide à ssh-keygen avec
    # PowerShell 5.1 comme 7 (un argument vide passé directement serait perdu).
    $p = Start-Process -FilePath (Join-Path $Ssh 'ssh-keygen.exe') -NoNewWindow -Wait -PassThru `
        -ArgumentList "-q -t ed25519 -N `"`" -C purpleops-pc -f `"$Key`""
    if ($p.ExitCode) { throw "ssh-keygen en echec ($($p.ExitCode))" }
}
$sid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
icacls $Key /inheritance:r /grant:r "*${sid}:F" | Out-Null

# 2. Clé d'hôte de wol-pi, vérifiée par le canal déjà de confiance (f4blox@wol-pi).
$scan = & (Join-Path $Ssh 'ssh-keyscan.exe') -t ed25519 $Pi 2>$null | Where-Object { $_ -match '^\S+ ssh-ed25519 ' }
if (-not $scan) { throw "wol-pi ($Pi) injoignable : Tailscale connecte ?" }
Set-Content -Path $Known -Value $scan -Encoding ascii
$seen = ((& (Join-Path $Ssh 'ssh-keygen.exe') -lf $Known) -split ' ')[1]
$real = ((ssh $Admin 'ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub') -split ' ')[1]
Write-Host "Cle d'hote de wol-pi : vue $seen / annoncee $real"
if (-not $seen -or $seen -ne $real) { Remove-Item $Known; throw "Empreintes differentes : arret (rien n'est declare sur le Pi)." }

# 3. Déclaration du PC sur le Pi (ajout sans toucher aux téléphones).
$ip = (& "$env:ProgramFiles\Tailscale\tailscale.exe" ip -4 | Select-Object -First 1).Trim()
if ($ip -notmatch '^100\.\d+\.\d+\.\d+$') { throw "IP Tailscale de ce PC introuvable ($ip)" }
$t, $b, $null = (Get-Content "$Key.pub" -Raw).Trim() -split ' '
$lines = @(
    "restrict,from=`"$ip`",command=`"/usr/local/bin/wake-request`" $t $b purpleops-pc",
    "restrict,from=`"$ip`",command=`"/usr/local/bin/power-request`" $t $b purpleops-pc"
)
foreach ($l in $lines) {
    $l | ssh $Admin 'sudo purpleops-keys add' | Out-Null
    if ($LASTEXITCODE) {
        Write-Host "Ajout automatique impossible. Sur wol-pi : sudo purpleops-keys add, puis colle :"
        Write-Host $l
    }
}
ssh $Admin 'sudo purpleops-keys list'

# 4. Test : état des machines vu par le Pi, avec la clé du PC. Fichier de config
#    (chemins entre guillemets, en « / ») : PowerShell 5.1 transmet mal les guillemets
#    imbriqués à ssh.exe, et le chemin contient un espace.
$cfg = Join-Path $Dir 'wolpi_ssh_config'
$k2 = $Key -replace '\\', '/'; $h2 = $Known -replace '\\', '/'
Set-Content -Path $cfg -Encoding ascii -Value @(
    'Host wolpi-purpleops', "  HostName $Pi", "  IdentityFile `"$k2`"", "  UserKnownHostsFile `"$h2`"",
    '  IdentitiesOnly yes', '  BatchMode yes', '  StrictHostKeyChecking yes')
Write-Host '--- Test (doit afficher {"proxmox":...}) :'
ssh -F $cfg -l power wolpi-purpleops status
