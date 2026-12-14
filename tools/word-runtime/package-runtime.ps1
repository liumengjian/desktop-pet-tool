# Rebuild the on-demand standalone LibreOffice runtime without installing Office.
param(
    [string]$SourceRoot = '',
    [string]$Out = '',
    [switch]$FetchOfficialSource
)
$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$version = '26.2.7'
$sourceName = "LibreOffice_${version}_Win_x86-64.msi"
$sourceUrl = "https://download.documentfoundation.org/libreoffice/stable/$version/win/x86_64/$sourceName"
$sourceSha = '480fecf759fc6393bd614fbf43753eb95a8198fc1a065d41b727e3b664cd1e59'
$tag = 'lo-26-2-7-win-x64-v1'
$zipName = "libreoffice-$version-win-x64-v1.zip"
if (-not $SourceRoot) { $SourceRoot = Join-Path $repo '.preview/word-runtime/admin' }
if (-not $Out) { $Out = Join-Path $repo 'deploy/word-runtime/pack' }
if ($FetchOfficialSource) {
    $downloadRoot = Join-Path $repo '.preview/word-runtime'
    New-Item -ItemType Directory -Force -Path $downloadRoot | Out-Null
    $msi = Join-Path $downloadRoot $sourceName
    if (-not (Test-Path -LiteralPath $msi)) {
        & curl.exe --fail --location --retry 2 --output ($msi + '.part') $sourceUrl
        if ($LASTEXITCODE -ne 0) { throw 'Official runtime download failed' }
        if ((Get-FileHash -LiteralPath ($msi + '.part') -Algorithm SHA256).Hash.ToLower() -ne $sourceSha) { throw 'Official runtime SHA256 mismatch' }
        Move-Item -LiteralPath ($msi + '.part') -Destination $msi
    }
    if ((Get-FileHash -LiteralPath $msi -Algorithm SHA256).Hash.ToLower() -ne $sourceSha) { throw 'Official runtime SHA256 mismatch' }
    $extractTarget = [IO.Path]::GetFullPath($SourceRoot)
    $extractLog = Join-Path $downloadRoot 'msi-extract.log'
    $process = Start-Process -FilePath "$env:SystemRoot/System32/msiexec.exe" -WindowStyle Hidden -PassThru -ArgumentList @('/a',('"'+$msi+'"'),'/qn',('TARGETDIR="'+$extractTarget+'"'),'/L*v',('"'+$extractLog+'"'))
    Write-Output "Administrative extraction PID=$($process.Id); ports=none"
    $process.WaitForExit()
    if ($process.ExitCode -notin @(0,3010)) { throw "Runtime extraction failed: $($process.ExitCode)" }
}
$source = (Resolve-Path -LiteralPath $SourceRoot).Path.TrimEnd('\')
foreach ($required in @('program/soffice.com','program/soffice.exe','program/soffice.bin','share/registry')) {
    if (-not (Test-Path -LiteralPath (Join-Path $source $required))) { throw "Runtime incomplete: $required" }
}
# MSI administrative images put bundled redistributable fonts in Fonts/.
# Keep these under LibreOffice's own font directory so no system font install is needed.
if (Test-Path -LiteralPath (Join-Path $source 'Fonts')) {
    $fontDestination = Join-Path $source 'share/fonts/truetype'
    New-Item -ItemType Directory -Force -Path $fontDestination | Out-Null
    Get-ChildItem -LiteralPath (Join-Path $source 'Fonts') -File | Copy-Item -Destination $fontDestination -Force
}
# App-local VC++ runtimes from the official x64 MSI; never install system-wide.
if (Test-Path -LiteralPath (Join-Path $source 'System64')) {
    Get-ChildItem -LiteralPath (Join-Path $source 'System64') -File -Filter '*.dll' |
        Copy-Item -Destination (Join-Path $source 'program') -Force
}
# The MSI administrative image leaves an unreplaced <installmode> placeholder in
# bootstrap.ini; LibreOffice reads it as a corrupt configuration and pops a
# "bootstrap.ini is damaged" dialog on every headless launch. Rewrite it to the
# portable install mode so the standalone engine starts without system install.
$bootstrapIni = Join-Path $source 'program/bootstrap.ini'
if (Test-Path -LiteralPath $bootstrapIni) {
    $iniText = [IO.File]::ReadAllText($bootstrapIni)
    if ($iniText -match '<installmode>') {
        $iniText = $iniText.Replace('<installmode>', 'portable')
        [IO.File]::WriteAllText($bootstrapIni, $iniText, [Text.UTF8Encoding]::new($false))
        Write-Output "Patched bootstrap.ini InstallMode=portable"
    }
} else {
    throw "Runtime incomplete: program/bootstrap.ini"
}
New-Item -ItemType Directory -Force -Path $Out | Out-Null
$Out = (Resolve-Path -LiteralPath $Out).Path
$archive = Join-Path $Out $zipName
Add-Type -AssemblyName System.IO.Compression
Add-Type -AssemblyName System.IO.Compression.FileSystem
# Stream each file into ZIP; never buffer the entire engine in memory.
$buildingArchive = $archive + ".building-$PID"
$stream = [IO.File]::Open($buildingArchive,[IO.FileMode]::CreateNew,[IO.FileAccess]::Write)
$zip = [IO.Compression.ZipArchive]::new($stream,[IO.Compression.ZipArchiveMode]::Create,$false)
try {
    foreach ($file in Get-ChildItem -LiteralPath $source -File -Recurse) {
        $relative = $file.FullName.Substring($source.Length + 1).Replace('\','/')
        if ($relative -notmatch '^(program|share|presets|help)/' -and $relative -match '\.(msi|cab)$') { continue }
        if ($relative -match '^(Fonts|System|System64)/') { continue }
        [IO.Compression.ZipFileExtensions]::CreateEntryFromFile($zip,$file.FullName,$relative,[IO.Compression.CompressionLevel]::Optimal) | Out-Null
    }
} finally { $zip.Dispose(); $stream.Dispose() }
Move-Item -LiteralPath $buildingArchive -Destination $archive -Force
$sha = (Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash.ToLower()
$manifest = [ordered]@{
    tag=$tag
    url="https://prina-1413661498.cos.ap-shanghai.myqcloud.com/desktop-pet-tool/word-runtime/pack/$zipName"
    sha256=$sha
    bytes=(Get-Item -LiteralPath $archive).Length
    entrypoint='program/soffice.com'
    version=$version
    sourceUrl=$sourceUrl
    sourceSha256=$sourceSha
}
$json = $manifest | ConvertTo-Json -Depth 4
$manifestPath = Join-Path (Split-Path -Parent $Out) 'manifest.json'
[IO.File]::WriteAllText($manifestPath,$json,[Text.UTF8Encoding]::new($false))
Write-Output "Runtime archive: $archive"
Write-Output "Bytes: $($manifest.bytes); SHA256: $sha"
Write-Output "Upload archive to: $($manifest.url)"
Write-Output "Manifest compiled into app: $manifestPath"
