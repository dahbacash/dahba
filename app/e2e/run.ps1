# The Windows side of run.sh: runs one phase of wallet.js in the test build of the app, on the
# local test network, in a data folder of its own.
#   run.ps1 <dahba.exe built with --features e2e> <phase> <data folder> <report file> ['<expect json>']
# Ends with exit code 0 only when the report closes with "DONE all passed".
param(
  [Parameter(Mandatory)][string]$Exe,
  [Parameter(Mandatory)][string]$Phase,
  [Parameter(Mandatory)][string]$Dir,
  [Parameter(Mandatory)][string]$Out,
  [string]$Expect = "null"
)
$ErrorActionPreference = "Stop"
New-Item -ItemType Directory -Force -Path $Dir | Out-Null
$script = Join-Path (Split-Path $Dir -Parent) "e2e-$Phase.js"
$head = "const PHASE = `"$Phase`"; const EXPECT = $Expect;"
$body = Get-Content -Raw (Join-Path $PSScriptRoot "wallet.js")
[IO.File]::WriteAllText($script, "$head`n$body")
Remove-Item -Force -ErrorAction SilentlyContinue $Out

$env:DAHBA_APP_DIR = $Dir
$env:DAHBA_NETWORK = "test"
$env:DAHBA_E2E_SCRIPT = $script
$env:DAHBA_E2E_OUT = $Out
# What the app writes to its two output streams is kept: a build for Windows has no terminal, and
# without this a panic leaves nothing but an exit code
$says = "$Out.app.txt"
$app = Start-Process -FilePath $Exe -PassThru -RedirectStandardOutput "$says.out" -RedirectStandardError "$says.err"
$seconds = if ($env:E2E_SECONDS) { [int]$env:E2E_SECONDS } else { 540 }
# The phase that mines with no end says when it mines and when it has stopped. At each of the two,
# Windows is asked who wants the computer awake: the app's reason is the sentence it gave.
$awake = @{}
for ($i = 0; $i -lt $seconds; $i++) {
  foreach ($state in "mining", "stopped") {
    if (-not $awake.ContainsKey($state) -and (Test-Path $Out) -and (Select-String -Path $Out -Pattern "^AWAKE $state" -Quiet)) {
      $awake[$state] = [bool]((powercfg /requests | Out-String) -match "Dahba is mining")
    }
  }
  if ((Test-Path $Out) -and (Select-String -Path $Out -Pattern '^DONE' -Quiet)) { break }
  if ($app.HasExited) { Write-Output "the app stopped by itself, exit code $($app.ExitCode)"; break }
  Start-Sleep -Seconds 1
}
if ($env:E2E_SHOT -and -not $app.HasExited) { & (Join-Path $PSScriptRoot "shot.ps1") $env:E2E_SHOT }
if (-not $app.HasExited) {
  # Asked to close first, so that the node shuts down the way it does for a person
  $app.CloseMainWindow() | Out-Null
  if (-not $app.WaitForExit(20000)) { Stop-Process -Id $app.Id -Force }
}
if (Test-Path $Out) { Get-Content $Out }
if ($awake.Count -gt 0) {
  if ($awake["mining"] -and $awake.ContainsKey("stopped") -and -not $awake["stopped"]) {
    Write-Output "ok   Windows was asked to stay awake while the app mined, and no longer once it had stopped"
  } else {
    Write-Output "FAIL Windows asked to stay awake: $($awake['mining']) while the app mined, $($awake['stopped']) after it had stopped"
    powercfg /requests
    exit 1
  }
}
if ((Test-Path $Out) -and (Select-String -Path $Out -Pattern '^DONE all passed' -Quiet)) { exit 0 }
# It did not pass: what the app said, and the end of its node's log
foreach ($file in "$says.err", "$says.out") {
  if ((Test-Path $file) -and (Get-Item $file).Length -gt 0) { Write-Output "--- $file"; Get-Content $file -Tail 80 }
}
Get-ChildItem -Recurse -Filter *.log $Dir -ErrorAction SilentlyContinue | ForEach-Object { Write-Output "--- $($_.FullName)"; Get-Content $_.FullName -Tail 40 }
exit 1
