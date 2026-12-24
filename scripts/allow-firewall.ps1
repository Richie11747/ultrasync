#Requires -RunAsAdministrator
# Allows usync.exe to accept connections, from the local subnet only.
param([Parameter(Mandatory)][string]$Usync)
$ErrorActionPreference = 'Stop'
$path = (Resolve-Path $Usync).Path
Get-NetFirewallRule -DisplayName 'usync' -ErrorAction SilentlyContinue | Remove-NetFirewallRule
New-NetFirewallRule -DisplayName 'usync' -Direction Inbound -Action Allow -Program $path `
  -Protocol TCP -LocalPort 47800, 47801 -RemoteAddress LocalSubnet -Profile Any | Out-Null
New-NetFirewallRule -DisplayName 'usync' -Direction Inbound -Action Allow -Program $path `
  -Protocol UDP -LocalPort 5353 -RemoteAddress LocalSubnet -Profile Any | Out-Null
Write-Host "Allowed $path from the local subnet."
