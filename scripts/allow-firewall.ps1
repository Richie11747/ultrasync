#Requires -RunAsAdministrator
# Allows UltraSync to accept connections, from the local subnet only.
param([Parameter(Mandatory)][string[]]$Usync)
# These cmdlets ignore $ErrorActionPreference of the caller, hence -ErrorAction below.
$ErrorActionPreference = 'Stop'
Get-NetFirewallRule -DisplayName 'usync' -ErrorAction SilentlyContinue | Remove-NetFirewallRule -ErrorAction Stop
foreach ($file in $Usync) {
  $path = (Resolve-Path -LiteralPath $file).Path
  # Windows adds blocking rules if someone once clicked Cancel in its own question,
  # and those win over the rules below.
  Get-NetFirewallApplicationFilter -Program $path -ErrorAction SilentlyContinue |
    Get-NetFirewallRule -ErrorAction SilentlyContinue | Where-Object Action -eq 'Block' |
    Remove-NetFirewallRule -ErrorAction Stop
  New-NetFirewallRule -DisplayName 'usync' -Direction Inbound -Action Allow -Program $path `
    -Protocol TCP -LocalPort 47800, 47801 -RemoteAddress LocalSubnet -Profile Any -ErrorAction Stop | Out-Null
  New-NetFirewallRule -DisplayName 'usync' -Direction Inbound -Action Allow -Program $path `
    -Protocol UDP -LocalPort 5353 -RemoteAddress LocalSubnet -Profile Any -ErrorAction Stop | Out-Null
  Write-Host "Allowed $path from the local subnet."
}
