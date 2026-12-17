# Downloads the glTF sample models listed in assets.lock into assets/ and checks
# each file's SHA-256 against the lock. Works in Windows PowerShell 5.1 and PowerShell 7.
#
# Usage: fetch-assets.ps1 [Model ...]
#   With no arguments every model in assets.lock is fetched; otherwise only the
#   named model folders (for example: fetch-assets.ps1 Fox Lantern).
#   If scripts are blocked: powershell -ExecutionPolicy Bypass -File fetch-assets.ps1
# Files already present with the right hash are left alone, so a rerun only
# downloads what is missing or wrong.
param([Parameter(ValueFromRemainingArguments = $true)][string[]]$Models = @())

$ErrorActionPreference = 'Stop'
# The progress bar makes Invoke-WebRequest many times slower in PowerShell 5.
$ProgressPreference = 'SilentlyContinue'
# PowerShell 5 can default to TLS 1.0, which GitHub refuses.
[Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

function Stop-Fetch([string]$Message) {
    [Console]::Error.WriteLine("error: $Message")
    exit 1
}

$lock = Join-Path $PSScriptRoot 'assets.lock'
$destRoot = Join-Path $PSScriptRoot 'assets'

# The lock pins one commit so the bytes never change under us.
$commit = $null
$entries = @()
foreach ($line in Get-Content -LiteralPath $lock) {
    if (-not $commit -and $line -match '^# commit ([0-9a-f]{40})') {
        $commit = $Matches[1]
    } elseif ($line -match '^([0-9a-f]{64})\s+(\d+)\s+(\S+)\s*$') {
        $entries += [pscustomobject]@{ Hash = $Matches[1]; Size = $Matches[2]; Path = $Matches[3] }
    }
}
if (-not $commit) { Stop-Fetch "no '# commit <sha>' line in $lock" }
$base = "https://raw.githubusercontent.com/KhronosGroup/glTF-Sample-Assets/$commit/Models"

foreach ($model in $Models) {
    if (-not ($entries | Where-Object { $_.Path.StartsWith("$model/") })) {
        Stop-Fetch "no model '$model' in assets.lock"
    }
}

$checked = 0
$fetched = 0
foreach ($entry in $entries) {
    $path = $entry.Path
    $model = $path.Split('/')[0]
    if ($Models.Count -gt 0 -and $Models -notcontains $model) { continue }
    if ($path.StartsWith('/') -or $path.Contains('..')) { Stop-Fetch "bad path in assets.lock: $path" }

    $file = Join-Path $destRoot $path.Replace('/', [IO.Path]::DirectorySeparatorChar)
    $checked++
    if ((Test-Path -LiteralPath $file -PathType Leaf) -and
        (Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash -eq $entry.Hash) {
        Write-Output "ok          $path"
        continue
    }

    # Download beside the target and rename only once the hash matches, so an
    # interrupted or corrupt download never sits under the real name.
    New-Item -ItemType Directory -Force -Path (Split-Path -Parent $file) | Out-Null
    $tmp = "$file.part"
    try {
        Invoke-WebRequest -Uri "$base/$path" -OutFile $tmp -UseBasicParsing
    } catch {
        Remove-Item -LiteralPath $tmp -Force -ErrorAction SilentlyContinue
        Stop-Fetch "download failed: $path ($($_.Exception.Message))"
    }
    $got = (Get-FileHash -LiteralPath $tmp -Algorithm SHA256).Hash
    if ($got -ne $entry.Hash) {
        Remove-Item -LiteralPath $tmp -Force
        Stop-Fetch "hash mismatch for $path (expected $($entry.Hash), got $($got.ToLower()))"
    }
    Move-Item -LiteralPath $tmp -Destination $file -Force
    $fetched++
    Write-Output "downloaded  $path ($($entry.Size) bytes)"
}

Write-Output "$checked files verified, $fetched downloaded, in $destRoot"
