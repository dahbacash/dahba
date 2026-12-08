# The Windows side of update.sh: tries the app's own "Update now" from end to end.
#   update.ps1 <old test dahba.exe> <offer folder> <work folder>
# <old test dahba.exe>: built with the test hook, an older version number, and this machine as its
# address for updates. <offer folder>: latest.json and the installer it names, signed with the key
# whose public half that test build carries (the workflow makes one for the run; the real update
# key never leaves the release machine).
# The "update" phase of wallet.js presses "Update now". The app then fetches the installer, checks
# its signature, closes and runs it; the installer opens the installed copy. Ends with exit code 0
# only when that copy has the offered version and is running by itself.
param(
  [Parameter(Mandatory)][string]$Exe,
  [Parameter(Mandatory)][string]$Offer,
  [Parameter(Mandatory)][string]$Work
)
$ErrorActionPreference = "Stop"
New-Item -ItemType Directory -Force -Path "$Work\data" | Out-Null
$script = "$Work\e2e-update.js"
$out = "$Work\report.txt"
$body = Get-Content -Raw (Join-Path $PSScriptRoot "wallet.js")
[IO.File]::WriteAllText($script, "const PHASE = `"update`"; const EXPECT = null;`n$body")
$wanted = (Get-Content -Raw "$Offer\latest.json" | ConvertFrom-Json).version
$installed = "$env:LOCALAPPDATA\Dahba\dahba.exe"
if (Test-Path $installed) { Write-Output "a copy is installed already: this test wants a machine without one"; exit 1 }
# The old copy runs from the place an installer puts the app, as on a computer that has the app:
# the installer then meets the very program it replaces, which is still on its way out
New-Item -ItemType Directory -Force -Path (Split-Path $installed) | Out-Null
Copy-Item $Exe $installed
$Exe = $installed

$server = Start-Process python -ArgumentList @("-m", "http.server", "8765", "--bind", "127.0.0.1", "--directory", $Offer) -PassThru -WindowStyle Hidden -RedirectStandardError "$Work\server.log" -RedirectStandardOutput "$Work\server.out"
Start-Sleep -Seconds 2

function Fail($why) {
  Write-Output "FAIL $why"
  foreach ($file in $out, "$Work\server.log", "$Work\app.err.txt", "$Work\app.out.txt") {
    if ((Test-Path $file) -and (Get-Item $file).Length -gt 0) { Write-Output "--- $file"; Get-Content $file -Tail 40 }
  }
  Get-Process -ErrorAction SilentlyContinue | Where-Object { $_.Name -match "dahba|installer|setup" } | ForEach-Object { Write-Output "running: $($_.Id) $($_.Name) $($_.Path) window: $($_.MainWindowTitle)" }
  # What an installer that gave up says is on the screen and nowhere else
  if ($env:E2E_SHOT) { & (Join-Path $PSScriptRoot "shot.ps1") ($env:E2E_SHOT -replace "\.png$", "-failed.png") }
  Get-Process -ErrorAction SilentlyContinue | Where-Object { $_.Name -match "installer|setup" } | Stop-Process -Force -ErrorAction SilentlyContinue
  Get-Process dahba -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
  Stop-Process -Id $server.Id -Force -ErrorAction SilentlyContinue
  Forget
  exit 1
}

$env:DAHBA_APP_DIR = "$Work\data"
$env:DAHBA_NETWORK = "test"
# The installer opens the installed copy as the signed-in user, with that user's settings and not
# with what this script sets (seen in the first run: it came up on an empty data folder). So the
# data folder and the network are that user's settings while this runs.
[Environment]::SetEnvironmentVariable("DAHBA_APP_DIR", "$Work\data", "User")
[Environment]::SetEnvironmentVariable("DAHBA_NETWORK", "test", "User")
function Forget { foreach ($name in "DAHBA_APP_DIR", "DAHBA_NETWORK") { [Environment]::SetEnvironmentVariable($name, $null, "User") } }
$env:DAHBA_E2E_SCRIPT = $script
$env:DAHBA_E2E_OUT = $out
$app = Start-Process -FilePath $Exe -PassThru -RedirectStandardOutput "$Work\app.out.txt" -RedirectStandardError "$Work\app.err.txt"
for ($i = 0; $i -lt 300; $i++) {
  if ((Test-Path $out) -and (Select-String -Path $out -Pattern '^(PRESSING|DONE)' -Quiet)) { break }
  if ($app.HasExited) { break }
  Start-Sleep -Seconds 1
}
if (Test-Path $out) { Get-Content $out }
if (-not ((Test-Path $out) -and (Select-String -Path $out -Pattern '^PRESSING' -Quiet))) { Fail "Update now was not pressed" }

# The old copy closes, the installer runs without questions, and the installed copy opens
function Now { (Get-Date).ToString("HH:mm:ss") }
Write-Output "$(Now) pressed; old copy is process $($app.Id)"
$new = $null
for ($i = 0; $i -lt 300; $i++) {
  if ($i % 15 -eq 0) {
    Get-Process -ErrorAction SilentlyContinue | Where-Object { $_.Name -match "dahba|installer|setup" } | ForEach-Object { Write-Output "$(Now)   $($_.Id) $($_.Name) window: $($_.MainWindowTitle)" }
  }
  if ($app.HasExited -and (Test-Path $installed)) {
    $new = Get-Process dahba -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $installed -and $_.Id -ne $app.Id } | Select-Object -First 1
    if ($new) { break }
  }
  Start-Sleep -Seconds 1
}
Write-Output "$(Now) waited; old copy gone: $($app.HasExited); a new one open: $($null -ne $new)"
if (-not $app.HasExited) { Fail "the old copy is still running" }
if (-not (Test-Path $installed)) { Fail "nothing was installed" }
if (-not $new) { Fail "the installed copy did not open" }
$version = (Get-Item $installed).VersionInfo.ProductVersion
if (-not "$version".StartsWith($wanted)) { Fail "the installed copy is version $version, the offer was $wanted" }
if (Select-String -Path $installed -Pattern "DAHBA_E2E" -Encoding default -Quiet) { Fail "the installed copy has the test hook" }
$opened = Get-Date
Start-Sleep -Seconds 20
if ($new.HasExited) { Fail "the installed copy stopped by itself, exit code $($new.ExitCode)" }
if ($env:E2E_SHOT) { & (Join-Path $PSScriptRoot "shot.ps1") $env:E2E_SHOT }
Write-Output "the test address was asked for:"
Get-Content "$Work\server.log" -ErrorAction SilentlyContinue | Select-String "GET" | ForEach-Object { $_.Line }
# Said, not judged: whether the installed copy went on in the old copy's data folder (the picture
# shows the wallet then, and the first screen if it did not)
$written = @(Get-ChildItem -Recurse -File "$Work\data" -ErrorAction SilentlyContinue | Where-Object { $_.LastWriteTime -gt $opened }).Count
Write-Output "files the installed copy wrote in the old copy's data folder: $written"
Write-Output "PASS taken: the installed copy is version $version, process $($new.Id), wallet file kept: $(Test-Path "$Work\data\wallet.dahba")"

# An update also gets through over a copy that does not close: the installer waits for it, ends it
# and opens the app again (src-tauri/windows/hooks.nsh). Started the way the app starts it.
$setup = Get-ChildItem "$Offer\*-setup.exe" | Select-Object -First 1
$began = Get-Date
$again = Start-Process $setup.FullName -ArgumentList "/P", "/R", "/UPDATE" -PassThru
if (-not $again.WaitForExit(180000)) { Fail "the installer did not finish over a copy that stays open" }
if ($again.ExitCode -ne 0) { Fail "the installer gave up over a copy that stays open, exit code $($again.ExitCode)" }
if (-not $new.HasExited) { Fail "the copy that stayed open is still running after the installer" }
$after = $null
for ($i = 0; $i -lt 60; $i++) {
  $after = Get-Process dahba -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $installed -and $_.Id -ne $new.Id } | Select-Object -First 1
  if ($after) { break }
  Start-Sleep -Seconds 1
}
if (-not $after) { Fail "the app did not open again after the installer ended the copy that stayed open" }
Write-Output "PASS over a copy that stays open: the installer took $([int]((Get-Date) - $began).TotalSeconds) s and opened process $($after.Id)"
$new = $after
Start-Sleep -Seconds 5
$new.CloseMainWindow() | Out-Null
if (-not $new.WaitForExit(30000)) { Stop-Process -Id $new.Id -Force }
Stop-Process -Id $server.Id -Force -ErrorAction SilentlyContinue
Forget
exit 0
