# Downloads the runtime helpers next to ytm-lite.exe: mpv (audio engine), yt-dlp (stream resolver), deno (JS runtime yt-dlp uses for YouTube).
# Usage:  powershell -ExecutionPolicy Bypass -File setup.ps1 [-Autostart]
param([switch]$Autostart)
$ErrorActionPreference = 'Stop'
[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
$ProgressPreference = 'SilentlyContinue'
$dir = $PSScriptRoot
$tmp = Join-Path $env:TEMP 'ytmlite-setup'; New-Item -ItemType Directory -Force $tmp | Out-Null

Write-Host '1/3 yt-dlp ...'
Invoke-WebRequest 'https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp.exe' -OutFile "$dir\yt-dlp.exe"

Write-Host '2/3 deno ...'
Invoke-WebRequest 'https://github.com/denoland/deno/releases/latest/download/deno-x86_64-pc-windows-msvc.zip' -OutFile "$tmp\deno.zip"
Expand-Archive "$tmp\deno.zip" -DestinationPath $dir -Force

Write-Host '3/3 mpv ...'
if (-not (Test-Path "$dir\mpv.exe")) {
  $rel = Invoke-RestMethod 'https://api.github.com/repos/zhongfly/mpv-winbuild/releases/latest' -Headers @{ 'User-Agent' = 'ytm-lite-setup' }
  $asset = $rel.assets | Where-Object { $_.name -match '^mpv-x86_64-\d{8}-git-[0-9a-f]+\.7z$' } | Select-Object -First 1
  if (-not $asset) { throw 'Could not find an mpv build automatically. Download mpv.exe manually and put it next to ytm-lite.exe.' }
  Invoke-WebRequest $asset.browser_download_url -OutFile "$tmp\mpv.7z"
  $sz = @("$env:ProgramFiles\7-Zip\7z.exe", (Get-Command 7z -ErrorAction SilentlyContinue).Source) | Where-Object { $_ -and (Test-Path $_) } | Select-Object -First 1
  $out = "$tmp\mpv"; New-Item -ItemType Directory -Force $out | Out-Null
  if ($sz) { & $sz x "$tmp\mpv.7z" "-o$out" -y | Out-Null } else { tar -xf "$tmp\mpv.7z" -C $out }
  $exe = Get-ChildItem $out -Recurse -Filter mpv.exe | Select-Object -First 1
  if (-not $exe) { throw 'mpv.exe not found after extraction (install 7-Zip and re-run, or copy mpv.exe manually).' }
  Copy-Item $exe.FullName "$dir\mpv.exe" -Force
}
# Let the phone reach the player on home (Private) networks. Needs admin; skipped silently otherwise.
try {
  $isAdmin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
  if ($isAdmin -and -not (Get-NetFirewallRule -DisplayName 'YTM Lite remote' -ErrorAction SilentlyContinue)) {
    New-NetFirewallRule -DisplayName 'YTM Lite remote' -Direction Inbound -Action Allow -Protocol TCP -LocalPort 8765 -Profile Private | Out-Null
    Write-Host 'Firewall rule added for the phone remote (port 8765, private networks).'
  }
} catch {}
Remove-Item $tmp -Recurse -Force -ErrorAction SilentlyContinue

if ($Autostart) {
  $lnk = Join-Path ([Environment]::GetFolderPath('Startup')) 'YTM Lite.lnk'
  $s = (New-Object -ComObject WScript.Shell).CreateShortcut($lnk)
  $s.TargetPath = "$dir\ytm-lite.exe"; $s.Arguments = "--background"; $s.WorkingDirectory = $dir; $s.Save()
  Write-Host 'Autostart enabled.'
}
Write-Host 'Done. Run ytm-lite.exe (look for the tray icon).'
