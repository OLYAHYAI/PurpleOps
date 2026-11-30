# pc-power.ps1 — extinction du PC portable (Windows), appelée UNIQUEMENT par wol-pi.
#
# Installé dans C:\ProgramData\PurpleOps\pc-power.ps1 par install-pc-power.ps1.
# Commande imposée de la clé de wol-pi (C:\ProgramData\ssh\administrators_authorized_keys) :
#   restrict,from="100.117.55.112",command="powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -File C:\ProgramData\PurpleOps\pc-power.ps1" ssh-ed25519 AAAA… wol-pi-power
#
#   off     shutdown /s /t 60 (message affiché à l'écran ; annulable : `shutdown /a`) → result=scheduled
#   cancel  shutdown /a                                                         → result=cancelled
#   status  state=up
# Journal : Observateur d'événements › Application, source « PurpleOps ».
# Pas 'Stop' : `shutdown /a` sans extinction en attente écrit sur stderr, ce qui
# deviendrait une erreur fatale sous PowerShell 5.1.
$ErrorActionPreference = 'Continue'
$raw = [string]$env:SSH_ORIGINAL_COMMAND
$words = @($raw -split '\s+' | Where-Object { $_ })
$verb = if ($words.Count) { ($words[-1] -replace '[^a-z-]', '') } else { '' }
$caller = (([string]$env:SSH_CLIENT -split ' ')[0] -replace '[^0-9a-f.:]', '')
if (-not $caller) { $caller = 'local' }

function Log([string]$m) {
    try { Write-EventLog -LogName Application -Source PurpleOps -EventId 1000 -EntryType Information -Message "pc-power: $m caller=$caller" } catch {}
}

switch ($verb) {
    'off' {
        & "$env:SystemRoot\System32\shutdown.exe" /s /t 60 /c "PurpleOps : extinction demandee via wol-pi dans 1 min (annuler : shutdown /a)"
        if ($LASTEXITCODE -eq 0) { Log 'action=off result=scheduled'; 'result=scheduled' }
        else { Log "action=off result=error code=$LASTEXITCODE"; "result=error code=$LASTEXITCODE"; exit 1 }
    }
    'cancel' {
        & "$env:SystemRoot\System32\shutdown.exe" /a *> $null
        Log 'action=cancel result=cancelled'; 'result=cancelled'
    }
    'status' { 'state=up' }
    default { Log "action=rejected verb=$verb"; 'result=rejected'; exit 2 }
}
