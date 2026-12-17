param(
    [switch]$CheckDependency,
    [switch]$TestInstall,
    [string]$BuildDirectory = 'target/release',
    [string]$OutputDirectory = 'dist'
)
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
$conptyUrl = 'https://github.com/microsoft/terminal/releases/download/v1.25.3131.0/Microsoft.Windows.Console.ConPTY.1.25.261109001.nupkg'
$checksum = '2d4f846e9b59ab85977d4d15022c696b36e5400f6320608be1c75d3d0195fee7'
if (!(Select-String -LiteralPath 'crates/zed/build.rs' -SimpleMatch $conptyUrl -Quiet)) {
    throw 'Zed changed ConPTY. Review the package URL, checksum and x64 paths in windows.ps1.'
}
if ($CheckDependency) { return }
$version = $env:RELEASE_VERSION
if ($version -notmatch '^[0-9]+\.[0-9]+\.[0-9]+-[1-9][0-9]*$') { throw 'Invalid version' }
$compiler = Join-Path ${env:ProgramFiles(x86)} 'NSIS\makensis.exe'
$bin = (Resolve-Path $BuildDirectory).Path
$dist = New-Item -ItemType Directory -Force -Path $OutputDirectory
$output = Join-Path $dist.FullName "Ferron-$version-windows-x86_64.exe"

function Sign-Ferron([string]$File) {
    if ($env:FERRON_SIGN_THUMBPRINT) {
        & signtool.exe sign /sha1 $env:FERRON_SIGN_THUMBPRINT /fd SHA256 /tr http://timestamp.digicert.com /td SHA256 $File
        & signtool.exe verify /pa $File
    }
}

$build = $bin
if ($BuildDirectory -ne 'target/release') {
    $bin = (New-Item -ItemType Directory -Force -Path (Join-Path $dist.Parent.FullName 'staging')).FullName
    foreach ($file in 'ferron.exe','cli.exe','ferron-update.exe') {
        Copy-Item -LiteralPath (Join-Path $build $file) -Destination $bin -Force
    }
}
python "$PSScriptRoot\notices.py" $build "$bin\NOTICE.md"
$staging = New-Item -ItemType Directory -Path (Join-Path ([IO.Path]::GetTempPath()) ([guid]::NewGuid().ToString()))
try {
    $archive = Join-Path $staging.FullName 'conpty.zip'
    $cached = Join-Path $build "conpty-$checksum.zip"
    if (Test-Path -LiteralPath $cached) {
        Copy-Item -LiteralPath $cached -Destination $archive
    } else {
        Invoke-WebRequest -Uri $conptyUrl -OutFile $archive -MaximumRetryCount 3
    }
    if ((Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash -ne $checksum) {
        throw 'Unexpected Microsoft ConPTY package checksum'
    }
    if (!(Test-Path -LiteralPath $cached)) {
        Copy-Item -LiteralPath $archive -Destination $cached
    }
    Expand-Archive -LiteralPath $archive -DestinationPath $staging.FullName
    Copy-Item -LiteralPath (Join-Path $staging.FullName 'runtimes/win-x64/native/conpty.dll') -Destination $bin -Force
    Copy-Item -LiteralPath (Join-Path $staging.FullName 'build/native/runtimes/x64/OpenConsole.exe') -Destination $bin -Force
} finally {
    Remove-Item -LiteralPath $staging.FullName -Recurse -Force
}

foreach ($required in 'ferron.exe','cli.exe','ferron-update.exe','conpty.dll','OpenConsole.exe') {
    $path = Join-Path $bin $required
    if (!(Test-Path -LiteralPath $path -PathType Leaf)) { throw "Missing release file $path" }
}

foreach ($file in 'ferron.exe','cli.exe','ferron-update.exe') {
    Sign-Ferron (Join-Path $bin $file)
}
& $compiler "/DVERSION=$version" "/DBIN=$bin" "/DOUTPUT=$output" "$PSScriptRoot\windows.nsi"
Sign-Ferron $output
if (!$TestInstall) { return }
if ($env:GITHUB_ACTIONS -ne 'true') { throw 'Use an isolated Windows runner' }
$root = Join-Path $env:LOCALAPPDATA 'Programs\Ferron'
if (Test-Path $root) { throw 'Existing installation' }
foreach ($attempt in 1,2) {
    $result = Start-Process -FilePath $output -ArgumentList '/S' -Wait -PassThru
    if ($result.ExitCode -ne 0) { throw "Setup failed on attempt $attempt" }
    python "$PSScriptRoot\native_check.py" "$root" x86_64
    $reported = & "$root\bin\ferron.exe" --version
    if ($reported -notlike "*$version*") { throw "Wrong version $reported" }
    foreach ($installed in 'bin\ferron-update.exe','NOTICE.md','conpty.dll','x64\OpenConsole.exe') {
        if (!(Test-Path -LiteralPath (Join-Path $root $installed) -PathType Leaf)) { throw "Missing installed file $installed" }
    }
}
$result = Start-Process -FilePath "$root\Uninstall.exe" -ArgumentList '/S' -Wait -PassThru
if ($result.ExitCode -ne 0 -or (Test-Path "$root\Ferron.exe")) { throw 'Removal failed' }
