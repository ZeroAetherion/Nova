# Downloads the third-party installers that nova.iss bundles into
# build-support\redist\ and verifies each against a pinned SHA-256. Run it
# before compiling the installer (CI does: .github/workflows/release.yml).
# The files are not committed (build-support/redist/ is gitignored): they are
# upstream's signed binaries, fetched byte for byte, and a hash mismatch
# fails the build rather than shipping something nobody checked.
#
# Windows PowerShell 5.1 compatible (no ternaries, ASCII only).
[CmdletBinding()]
param(
    [string]$OutDir = ''
)
$ErrorActionPreference = 'Stop'
if (-not $OutDir) { $OutDir = Join-Path (Split-Path -Parent $MyInvocation.MyCommand.Path) 'redist' }
$ProgressPreference = 'SilentlyContinue'
# PowerShell 5.1 offers TLS 1.0 by default; GitHub requires 1.2+.
[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12

$redist = @(
    @{
        # ViGEmBus 1.22.0, the final release: the virtual Xbox 360 controller
        # bus. Signed by Nefarius Software Solutions e.U.; BSD-3-Clause
        # (licenses/ViGEmBus-BSD-3-Clause.txt).
        Name   = 'ViGEmBus_1.22.0_x64_x86_arm64.exe'
        Url    = 'https://github.com/nefarius/ViGEmBus/releases/download/v1.22.0/ViGEmBus_1.22.0_x64_x86_arm64.exe'
        Sha256 = '89220a7865076b342892f98865f3499fb7c4cfd673159e89d352c360fd014c6a'
        Signer = 'Nefarius Software Solutions e.U.'
    }
)

New-Item -ItemType Directory -Force $OutDir | Out-Null
foreach ($r in $redist) {
    $path = Join-Path $OutDir $r.Name
    $have = $false
    if (Test-Path $path) {
        $have = ((Get-FileHash $path -Algorithm SHA256).Hash -eq $r.Sha256)
    }
    if (-not $have) {
        Write-Host "Downloading $($r.Name)"
        Invoke-WebRequest -UseBasicParsing -Uri $r.Url -OutFile $path
    }
    $hash = (Get-FileHash $path -Algorithm SHA256).Hash
    if ($hash -ne $r.Sha256) {
        Remove-Item $path -Force
        throw "$($r.Name): SHA-256 $hash does not match the pinned $($r.Sha256)"
    }
    $sig = Get-AuthenticodeSignature $path
    if ($sig.Status -ne 'Valid' -or $sig.SignerCertificate.Subject -notlike "*$($r.Signer)*") {
        throw "$($r.Name): signature is $($sig.Status) ($($sig.SignerCertificate.Subject)), expected a valid one from $($r.Signer)"
    }
    Write-Host "OK  $($r.Name)  sha256=$($hash.ToLower())  signer=$($r.Signer)"
}
