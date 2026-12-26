#Requires -RunAsAdministrator
# What Windows has to know about a silent PC. UltraSync calls this when it turns
# a PC into one and back:
#   network  who may connect, and where commands may not
#   power    when it sleeps, and with $Wake also what wakes it; the old values
#            go to $Saved
#   undo     everything as it was
#   later    empty profiles of $Accounts that are in use go at the next start
param(
  [Parameter(Mandatory)][ValidateSet('network', 'power', 'undo', 'later')][string]$Do,
  [Parameter(Mandatory)][string]$Group,
  [string]$Program, [string]$Worker, [string]$WorkerName, [int[]]$Port, [string]$Saved, [string]$Wake, [string]$Accounts
)
# These cmdlets ignore $ErrorActionPreference of the caller, hence -ErrorAction below.
$ErrorActionPreference = 'Stop'

function Remove-Rules {
  Get-NetFirewallRule -Group $Group -ErrorAction SilentlyContinue | Remove-NetFirewallRule -ErrorAction Stop
}

# Minutes on mains power. SLEEP must not become hibernation: from that, some PCs
# do not wake up over the network.
$settings = @(
  @{ sub = 'SUB_SLEEP'; name = 'STANDBYIDLE'; value = 600 },
  @{ sub = 'SUB_SLEEP'; name = 'HIBERNATEIDLE'; value = 0 },
  @{ sub = 'SUB_VIDEO'; name = 'VIDEOIDLE'; value = 60 }
)

# Words are translated in the output of powercfg, numbers are not.
function Get-Setting($s) {
  $numbers = [regex]::Matches((powercfg /query SCHEME_CURRENT $s.sub $s.name | Out-String), '0x[0-9a-fA-F]{8}')
  if ($numbers.Count -lt 2) { throw "powercfg does not know $($s.name)" }
  [Convert]::ToUInt32($numbers[$numbers.Count - 2].Value, 16)
}

function Set-Setting($s, $value) {
  powercfg /setacvalueindex SCHEME_CURRENT $s.sub $s.name $value
  if ($LASTEXITCODE) { throw "powercfg refused $($s.name)" }
}

switch ($Do) {
  'network' {
    Remove-Rules
    $in = @{ Group = $Group; Direction = 'Inbound'; Action = 'Allow'; Program = $Program; RemoteAddress = 'LocalSubnet'; Profile = 'Any'; ErrorAction = 'Stop' }
    New-NetFirewallRule @in -DisplayName "$Group, paired PCs" -Protocol TCP -LocalPort $Port | Out-Null
    New-NetFirewallRule @in -DisplayName "$Group, finding PCs" -Protocol UDP -LocalPort 5353 | Out-Null
    # Commands get to the internet, but to nothing at home: not to the router, not
    # to other PCs. Windows recognizes them by their account.
    $near = '10.0.0.0/8', '100.64.0.0/10', '169.254.0.0/16', '172.16.0.0/12', '192.168.0.0/16', 'fc00::/7', 'fe80::/10'
    $out = @{ Group = $Group; Direction = 'Outbound'; Action = 'Block'; Profile = 'Any'; ErrorAction = 'Stop' }
    $commands = @{ LocalUser = "D:(A;;CC;;;$Worker)" }, @{ Service = $WorkerName }
    foreach ($who in $commands) {
      foreach ($where in $near, 'LocalSubnet') {
        New-NetFirewallRule @out @who -DisplayName "$Group, commands stay out of the home network" -RemoteAddress $where | Out-Null
      }
      # With it, one signal could reach every device at once. The web works without.
      New-NetFirewallRule @out @who -DisplayName "$Group, commands use no UDP" -Protocol UDP | Out-Null
    }
    # A ping is sent by Windows itself too, so the rule cannot tell who wants it.
    $near4, $near6 = @($near -notlike '*::*'), @($near -like '*::*')
    foreach ($ping in @{ Protocol = 'ICMPv4'; IcmpType = 8; to = $near4 }, @{ Protocol = 'ICMPv6'; IcmpType = 128; to = $near6 }) {
      foreach ($where in $ping.to, 'LocalSubnet') {
        New-NetFirewallRule @out -DisplayName "$Group, no pings at home" -Protocol $ping.Protocol -IcmpType $ping.IcmpType -RemoteAddress $where | Out-Null
      }
    }
    foreach ($where in $near, 'LocalSubnet') {
      # Shared folders are opened by Windows itself, whoever asks for them.
      New-NetFirewallRule @out -DisplayName "$Group, no shared folders at home" -Program System -Protocol TCP -RemotePort 139, 445 -RemoteAddress $where | Out-Null
      New-NetFirewallRule @out -DisplayName "$Group, no web folders at home" -Service WebClient -RemoteAddress $where | Out-Null
    }
  }
  'power' {
    $old = @{ settings = @{}; adapters = @() }
    foreach ($s in $settings) { $old.settings[$s.name] = Get-Setting $s }
    $armed = powercfg /devicequery wake_armed
    $adapters = if ($Wake) { Get-NetAdapter -Physical -ErrorAction SilentlyContinue | Where-Object Status -eq 'Up' }
    foreach ($a in $adapters) {
      $p = Get-NetAdapterPowerManagement -Name $a.Name -ErrorAction SilentlyContinue
      if ($p) { $old.adapters += @{ name = $a.Name; device = $a.InterfaceDescription; magic = "$($p.WakeOnMagicPacket)"; pattern = "$($p.WakeOnPattern)"; armed = $armed -contains $a.InterfaceDescription } }
    }
    # Written before anything changes, and never over the values from before the first change.
    if (-not (Test-Path -LiteralPath $Saved)) { $old | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath $Saved -Encoding UTF8 }
    foreach ($s in $settings) { Set-Setting $s $s.value }
    powercfg /setactive SCHEME_CURRENT
    foreach ($a in $old.adapters) {
      # Only the signal from UltraSync wakes it, not every question on the network.
      try {
        if ($a.magic -ne 'Unsupported') { Set-NetAdapterPowerManagement -Name $a.name -WakeOnMagicPacket Enabled -NoRestart -ErrorAction Stop }
        if ($a.pattern -ne 'Unsupported') { Set-NetAdapterPowerManagement -Name $a.name -WakeOnPattern Disabled -NoRestart -ErrorAction Stop }
        powercfg /deviceenablewake $a.device
        Restart-NetAdapter -Name $a.name -ErrorAction Stop
      } catch { Write-Host "$($a.name) cannot wake this PC: $_" }
    }
  }
  'later' {
    # If the PC has become a silent one again in the meantime, they are needed.
    $code = "if (-not (Get-Service '$Group' -ErrorAction SilentlyContinue)) {
        foreach (`$a in '$Accounts'.Split(',')) { Get-CimInstance Win32_UserProfile -Filter ""SID = '`$a'"" | Remove-CimInstance }
      }
      Unregister-ScheduledTask -TaskName '$Group removal' -Confirm:`$false"
    $run = '-NoProfile -NonInteractive -EncodedCommand ' + [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($code))
    $task = @{
      TaskName = "$Group removal"; User = 'SYSTEM'; RunLevel = 'Highest'; Force = $true; ErrorAction = 'Stop'
      Action = New-ScheduledTaskAction -Execute "$env:SystemRoot\System32\WindowsPowerShell\v1.0\powershell.exe" -Argument $run
      Trigger = New-ScheduledTaskTrigger -AtStartup
      Settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries
    }
    Register-ScheduledTask @task | Out-Null
  }
  'undo' {
    Remove-Rules
    if ($Saved -and (Test-Path -LiteralPath $Saved)) {
      $old = Get-Content -Raw -LiteralPath $Saved -Encoding UTF8 | ConvertFrom-Json
      foreach ($s in $settings) { Set-Setting $s $old.settings.($s.name) }
      powercfg /setactive SCHEME_CURRENT
      foreach ($a in $old.adapters) {
        try {
          if ($a.magic -ne 'Unsupported') { Set-NetAdapterPowerManagement -Name $a.name -WakeOnMagicPacket $a.magic -NoRestart -ErrorAction Stop }
          if ($a.pattern -ne 'Unsupported') { Set-NetAdapterPowerManagement -Name $a.name -WakeOnPattern $a.pattern -NoRestart -ErrorAction Stop }
          if (-not $a.armed) { powercfg /devicedisablewake $a.device }
        } catch { Write-Host "$($a.name): $_" }
      }
      Remove-Item -LiteralPath $Saved
    }
  }
}
