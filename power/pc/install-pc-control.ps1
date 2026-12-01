# install-pc-control.ps1 — autorise screenview.exe (page « Homelab ») à allumer et
# éteindre les serveurs via wol-pi. PowerShell NORMAL (pas administrateur).
#
# 1. crée la clé du PC : %APPDATA%\PurpleOps\wolpi_ed25519 (lisible par toi seul) ;
# 2. épingle la clé d'hôte de wol-pi (%APPDATA%\PurpleOps\wolpi_known_hosts), lue par
#    ta connexion SSH habituelle (déjà vérifiée) ;
# 3. déclare le PC sur le Pi : ouvre une session SSH interactive « sudo purpleops-keys add »
#    (mot de passe sudo du Pi), les 2 lignes du PC sont déjà dans le presse-papiers ;
# 4. teste « status » avec la clé du PC.
# Prérequis : `ssh f4blox@100.117.55.112` fonctionne déjà depuis ce PC.
#
# 'Continue' et non 'Stop' : sous PowerShell 5.1, toute ligne qu'un programme natif
# (ssh-keyscan, ssh) écrit sur stderr deviendrait une erreur fatale. Les échecs sont
# testés explicitement ($LASTEXITCODE, contenu des réponses).
$ErrorActionPreference = 'Continue'
$Pi = '100.117.55.112'
$Admin = "f4blox@$Pi"
$Dir = Join-Path $env:APPDATA 'PurpleOps'
$Key = Join-Path $Dir 'wolpi_ed25519'
$Known = Join-Path $Dir 'wolpi_known_hosts'
$Ssh = Join-Path $env:SystemRoot 'System32\OpenSSH'
New-Item -ItemType Directory -Force $Dir -ErrorAction Stop | Out-Null

# 1. Clé du PC (sans phrase de passe : screenview l'utilise sans interaction ; les
#    commandes imposées du Pi limitent ce qu'elle permet).
if (-not (Test-Path $Key)) {
    # Start-Process + chaîne d'arguments : `-N ""` arrive vide à ssh-keygen avec
    # PowerShell 5.1 comme 7 (un argument vide passé directement serait perdu).
    $p = Start-Process -FilePath (Join-Path $Ssh 'ssh-keygen.exe') -NoNewWindow -Wait -PassThru `
        -ArgumentList "-q -t ed25519 -N `"`" -C purpleops-pc -f `"$Key`""
    if ($p.ExitCode -or -not (Test-Path $Key)) { Write-Host "ssh-keygen en echec ($($p.ExitCode))"; return }
}
$sid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
icacls $Key /inheritance:r /grant:r "*${sid}:F" | Out-Null

# 2. Clé d'hôte de wol-pi, lue par ta connexion SSH habituelle (f4blox@wol-pi), dont la
#    clé d'hôte est déjà vérifiée par ton known_hosts : pas de ssh-keyscan (non authentifié,
#    et muet sous Windows le 01/12).
$hk = "$(ssh -o ConnectTimeout=15 $Admin 'cat /etc/ssh/ssh_host_ed25519_key.pub')".Trim()
if ($hk -notmatch '^ssh-ed25519 [A-Za-z0-9+/=]+') {
    Write-Host "Lecture impossible sur wol-pi. Teste a la main : ssh $Admin  (Tailscale connecte ?)"; return
}
$t0, $b0, $null = $hk -split ' '
Set-Content -Path $Known -Value "$Pi $t0 $b0" -Encoding ascii
Write-Host "Cle d'hote de wol-pi epinglee : $(& (Join-Path $Ssh 'ssh-keygen.exe') -lf $Known)"

# 3. Déclaration du PC sur le Pi.
$ip = "$(& "$env:ProgramFiles\Tailscale\tailscale.exe" ip -4 | Select-Object -First 1)".Trim()
if ($ip -notmatch '^100\.\d+\.\d+\.\d+$') { Write-Host "IP Tailscale de ce PC introuvable ($ip)"; return }
$t, $b, $null = (Get-Content "$Key.pub" -Raw).Trim() -split ' '
$lines = @(
    "restrict,from=`"$ip`",command=`"/usr/local/bin/wake-request`" $t $b purpleops-pc",
    "restrict,from=`"$ip`",command=`"/usr/local/bin/power-request`" $t $b purpleops-pc"
)
# Retour à la ligne FINAL : sinon la 2de ligne reste dans le terminal jusqu'à Entrée.
Set-Clipboard -Value (($lines -join "`n") + "`n")
Write-Host ''
Write-Host '=== Les 2 lignes du PC sont dans le presse-papiers. Dans la session qui s''ouvre :'
Write-Host '    1. mot de passe sudo du Pi   2. clic droit (ou Ctrl+V) pour coller   3. Entree'
Write-Host ''
ssh -t $Admin 'sudo purpleops-keys add'

# 4. Test : état des machines vu par le Pi, avec la clé du PC. Fichier de config
#    (chemins entre guillemets, en « / ») : PowerShell 5.1 transmet mal les guillemets
#    imbriqués à ssh.exe, et le chemin contient un espace.
$cfg = Join-Path $Dir 'wolpi_ssh_config'
$k2 = $Key -replace '\\', '/'; $h2 = $Known -replace '\\', '/'
Set-Content -Path $cfg -Encoding ascii -Value @(
    'Host wolpi-purpleops', "  HostName $Pi", "  IdentityFile `"$k2`"", "  UserKnownHostsFile `"$h2`"",
    '  IdentitiesOnly yes', '  BatchMode yes', '  StrictHostKeyChecking yes')
Write-Host ''
Write-Host '--- Test avec la cle du PC (doit afficher {"proxmox":...}) :'
ssh -F $cfg -l power wolpi-purpleops status
