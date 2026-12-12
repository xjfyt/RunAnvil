[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)][string] $RunAnvilExe,
    [Parameter(Mandatory = $true)][string] $CoreutilsExe,
    [Parameter(Mandatory = $true)][string] $FastshExe,
    [Parameter(Mandatory = $true)][string] $Destination,
    [switch] $WithoutAliases
)

$ErrorActionPreference = 'Stop'
$locked = Get-Content -Raw -LiteralPath (Join-Path $PSScriptRoot '../components.lock.json') | ConvertFrom-Json
$runanvil = (Resolve-Path -LiteralPath $RunAnvilExe).Path
$coreutils = (Resolve-Path -LiteralPath $CoreutilsExe).Path
$fastsh = (Resolve-Path -LiteralPath $FastshExe).Path
$destinationPath = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Destination)

function Assert-Hash([string] $ProgramPath, [string] $Expected) {
    $actual = (Get-FileHash -LiteralPath $ProgramPath -Algorithm SHA256).Hash
    if ($actual -ine $Expected) {
        throw "SHA-256 mismatch for $ProgramPath. Expected $Expected, got $actual."
    }
}

Assert-Hash $coreutils $locked.coreutils.sha256
Assert-Hash $fastsh $locked.fastsh.sha256
if (Test-Path -LiteralPath $destinationPath) {
    throw 'Destination already exists. Select a new directory for the candidate.'
}

New-Item -ItemType Directory -Path $destinationPath | Out-Null
$components = Join-Path $destinationPath 'components'
$componentBin = Join-Path $components 'bin'
New-Item -ItemType Directory -Path $componentBin | Out-Null
$stagedRunAnvil = Join-Path $destinationPath 'runanvil.exe'
$stagedCoreutils = Join-Path $components 'coreutils.exe'
$stagedFastsh = Join-Path $components 'fastsh.exe'
Copy-Item -LiteralPath $runanvil -Destination $stagedRunAnvil
Copy-Item -LiteralPath $coreutils -Destination $stagedCoreutils
Copy-Item -LiteralPath $fastsh -Destination $stagedFastsh
Assert-Hash $stagedCoreutils $locked.coreutils.sha256
Assert-Hash $stagedFastsh $locked.fastsh.sha256

$aliases = @()
if (-not $WithoutAliases) {
    $aliases = @($locked.coreutilsAliases)
    foreach ($name in $aliases) {
        $aliasPath = Join-Path $componentBin "$name.exe"
        New-Item -ItemType HardLink -Path $aliasPath -Target $stagedCoreutils | Out-Null
    }
}

$manifest = [ordered] @{
    schemaVersion = 1
    platform = $locked.platform
    coreutils = [ordered] @{ version = $locked.coreutils.version; sha256 = $locked.coreutils.sha256 }
    fastsh = [ordered] @{ version = $locked.fastsh.version; sha256 = $locked.fastsh.sha256 }
    coreutilsAliases = $aliases
}
$manifestPath = Join-Path $components 'manifest.json'
[IO.File]::WriteAllText($manifestPath, ($manifest | ConvertTo-Json -Depth 5) + [Environment]::NewLine, [Text.UTF8Encoding]::new($false))

& $stagedRunAnvil capabilities | Out-Null
if ($LASTEXITCODE -ne 0) {
    throw 'The staged program could not verify its installed components.'
}
Write-Output $stagedRunAnvil
