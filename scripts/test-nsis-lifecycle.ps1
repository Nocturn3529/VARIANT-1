[CmdletBinding()]
param(
    [ValidateSet('Lifecycle', 'Install', 'Uninstall')]
    [string]$Mode = 'Lifecycle',
    [string]$InstallerPath = '',
    [string]$InstallDirectory = ''
)

$ErrorActionPreference = 'Stop'
$projectRoot = Split-Path -Parent $PSScriptRoot
$metadata = Get-Content -LiteralPath (Join-Path $projectRoot 'package.json') -Raw | ConvertFrom-Json
$product = $metadata.build.productName
$appName = $metadata.build.win.executableName
if (-not $appName) { $appName = $product }

function Get-InstallerGuid {
    if ($metadata.build.nsis.guid) {
        return ([guid]$metadata.build.nsis.guid).ToString('D')
    }
    # electron-builder uses UUIDv5 of appId in its NSIS namespace.
    $namespace = '50e065bc313411e69bab38c9862bdaf3'
    $domain = for ($index = 0; $index -lt $namespace.Length; $index += 2) {
        [Convert]::ToByte($namespace.Substring($index, 2), 16)
    }
    $sha = [Security.Cryptography.SHA1]::Create()
    try { $digest = $sha.ComputeHash([byte[]]($domain + [Text.Encoding]::UTF8.GetBytes($metadata.build.appId))) }
    finally { $sha.Dispose() }
    $digest[6] = ($digest[6] -band 15) -bor 80
    $digest[8] = ($digest[8] -band 63) -bor 128
    return [guid]::ParseExact([BitConverter]::ToString($digest, 0, 16).Replace('-', ''), 'N').ToString('D')
}

function Get-InstallerRegistrations {
    foreach ($hive in @('CurrentUser', 'LocalMachine')) {
        foreach ($view in @('Registry64', 'Registry32')) {
            $base = [Microsoft.Win32.RegistryKey]::OpenBaseKey($hive, $view)
            $location = $registration = $null
            try {
                $location = $base.OpenSubKey("Software\$installerGuid")
                $registration = $base.OpenSubKey("Software\Microsoft\Windows\CurrentVersion\Uninstall\$installerGuid")
                if ($location -or $registration) {
                    [pscustomobject]@{
                        Hive = $hive
                        Location = $(if ($location) { $location.GetValue('InstallLocation') })
                        Command = $(if ($registration) { $registration.GetValue('UninstallString') })
                    }
                }
            }
            finally {
                if ($registration) { $registration.Dispose() }
                if ($location) { $location.Dispose() }
                $base.Dispose()
            }
        }
    }
}

function Assert-NoReparsePoint([string]$Path) {
    try { $item = Get-Item -LiteralPath $Path -Force }
    catch [System.Management.Automation.ItemNotFoundException] { return }
    if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) {
        throw "Refusing an installer test path through a reparse point: $Path"
    }
}

function Assert-TestPath {
    for ($path = $destination; $path.Length -ge $temporaryRoot.Length; $path = [IO.Path]::GetDirectoryName($path)) {
        Assert-NoReparsePoint $path
        if ($path -eq $temporaryRoot) { break }
    }
}

function Assert-AppStopped {
    if (Get-Process -Name $appName -ErrorAction SilentlyContinue) {
        throw "Close the running $product before running the NSIS lifecycle test."
    }
}

function Assert-OwnedInstall {
    Assert-TestPath
    Assert-NoReparsePoint $uninstaller
    if (-not (Test-Path -LiteralPath $uninstaller -PathType Leaf)) {
        throw "NSIS uninstaller is missing: $uninstaller"
    }
    $registrations = @(Get-InstallerRegistrations)
    if (-not $registrations.Count) { throw "NSIS registration is missing for $destination" }
    foreach ($row in $registrations) {
        if ($row.Hive -ne 'CurrentUser' -or $row.Location -ne $destination -or
            $row.Command -notmatch '^"([^"]+)"\s+/currentuser\s*$' -or $Matches[1] -ne $uninstaller) {
            throw "NSIS registration does not belong to the isolated test installation: $destination"
        }
    }
}

function Invoke-Installer {
    $arguments = @('/S', '/currentuser', "/D=$destination")
    $process = Start-Process -FilePath $resolvedInstaller -ArgumentList $arguments -WindowStyle Hidden -Wait -PassThru
    if ($process.ExitCode -ne 0) { throw "NSIS installer exited with code $($process.ExitCode)" }
    $wait = [Diagnostics.Stopwatch]::StartNew()
    while ((-not (Test-Path -LiteralPath $appExecutable -PathType Leaf) -or
            -not (Test-Path -LiteralPath $uninstaller -PathType Leaf) -or
            -not @(Get-InstallerRegistrations).Count) -and $wait.Elapsed.TotalSeconds -lt 30) {
        Start-Sleep -Milliseconds 250
    }
    Assert-OwnedInstall
    Assert-NoReparsePoint $appExecutable
    if (-not (Test-Path -LiteralPath $appExecutable -PathType Leaf)) {
        throw "Installed application executable is missing: $appExecutable"
    }
}

function Invoke-PackagedSmoke {
    $previous = $env:VARIANT1_E2E_EXECUTABLE
    try {
        $env:VARIANT1_E2E_EXECUTABLE = $appExecutable
        & node (Join-Path $PSScriptRoot 'test-deck-electron-smoke.js') | Out-Host
        if ($LASTEXITCODE -ne 0) { throw "Installed Deck smoke exited with code $LASTEXITCODE" }
    }
    finally { $env:VARIANT1_E2E_EXECUTABLE = $previous }
}

function Remove-TestInstallation {
    Assert-AppStopped
    Assert-OwnedInstall
    $process = Start-Process -FilePath $uninstaller -ArgumentList '/S', '/currentuser' -WindowStyle Hidden -Wait -PassThru
    if ($process.ExitCode -ne 0) { throw "NSIS uninstaller exited with code $($process.ExitCode)" }
    $wait = [Diagnostics.Stopwatch]::StartNew()
    do {
        if (-not (Test-Path -LiteralPath $destination) -and -not @(Get-InstallerRegistrations).Count) { return }
        Start-Sleep -Milliseconds 250
    } while ($wait.Elapsed.TotalSeconds -lt 30)
    throw "NSIS uninstall left files or installer registration behind: $destination"
}

$installerGuid = Get-InstallerGuid
$temporaryRoot = [IO.Path]::GetFullPath([IO.Path]::GetTempPath()).TrimEnd('\')
if (-not $InstallDirectory) {
    if ($Mode -eq 'Uninstall') { throw 'Specify the isolated -InstallDirectory to uninstall.' }
    $InstallDirectory = Join-Path $temporaryRoot ("variant-1-install-smoke-" + [guid]::NewGuid().ToString('N'))
}
$destination = [IO.Path]::GetFullPath($InstallDirectory).TrimEnd('\')
if (-not $destination.StartsWith("$temporaryRoot\", [StringComparison]::OrdinalIgnoreCase)) {
    throw 'InstallDirectory must be below the system temporary directory.'
}
$appExecutable = Join-Path $destination "$appName.exe"
$uninstaller = Join-Path $destination "Uninstall $product.exe"

if ($Mode -eq 'Uninstall') {
    Remove-TestInstallation
    Write-Host "Verified NSIS uninstall removed $destination and its registration."
    return
}

Assert-AppStopped
$defaultExecutable = Join-Path $env:LOCALAPPDATA "Programs\$product\$appName.exe"
if (@(Get-InstallerRegistrations).Count -or (Test-Path -LiteralPath $defaultExecutable)) {
    throw "An existing $product installation or NSIS registration was found. Use a clean Windows environment for the lifecycle test."
}
Assert-TestPath
if (Test-Path -LiteralPath $destination) { throw "Refusing to reuse an existing test directory: $destination" }

if (-not $InstallerPath) {
    $filename = $metadata.build.win.artifactName.Replace('${version}', $metadata.version)
    $filename = $filename.Replace('${arch}', 'x64').Replace('${ext}', 'exe')
    $InstallerPath = Join-Path $projectRoot "dist\$filename"
}
$resolvedInstaller = (Get-Item -LiteralPath $InstallerPath).FullName
if (-not (Test-Path -LiteralPath $resolvedInstaller -PathType Leaf)) {
    throw "NSIS installer file is missing: $resolvedInstaller"
}
$result = [ordered]@{
    schema = 'variant1.nsis-lifecycle.v2'
    installer = $resolvedInstaller
    installer_sha256 = (Get-FileHash -LiteralPath $resolvedInstaller -Algorithm SHA256).Hash.ToLowerInvariant()
    install_directory = $destination
    app_executable = $appExecutable
    first_install = $false
    first_launch = $false
    reinstall = $false
    second_launch = $false
    uninstall = $false
}

try {
    Invoke-Installer
    $result.first_install = $true
    if ($Mode -eq 'Lifecycle') {
        $firstHash = (Get-FileHash -LiteralPath $appExecutable -Algorithm SHA256).Hash
        Invoke-PackagedSmoke
        $result.first_launch = $true

        Assert-AppStopped
        Assert-OwnedInstall
        Invoke-Installer
        if ((Get-FileHash -LiteralPath $appExecutable -Algorithm SHA256).Hash -ne $firstHash) {
            throw 'Same-version reinstall changed the installed executable hash.'
        }
        $result.reinstall = $true
        Invoke-PackagedSmoke
        $result.second_launch = $true
    }
}
catch {
    if ((Test-Path -LiteralPath $destination) -or @(Get-InstallerRegistrations).Count) {
        try { Remove-TestInstallation }
        catch { Write-Warning "Test uninstall could not be confirmed: $_" }
    }
    throw
}

if ($Mode -eq 'Lifecycle') {
    Remove-TestInstallation
    $result.uninstall = $true
}
$result | ConvertTo-Json -Depth 4
