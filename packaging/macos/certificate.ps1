# Gets what Mac apps are signed with, without a Mac. Run it on Windows, in PowerShell:
#
#     certificate.ps1 -Request     makes a key and a request for a certificate, FOLDER\sanderling.certSigningRequest
#     certificate.ps1 -Check       tries what -Finish does, but leaves the clipboard and all files alone
#     certificate.ps1 -Finish      puts all of it into the clipboard, for one secret on GitHub
#
# Between the two, Apple's website turns the request into a certificate for a Developer ID
# Application, and makes a team key (AuthKey_*.p8). Both go into the Downloads folder.
#
# The key of the certificate waits in Windows' own store for keys, for this user only, and is
# removed at the end. No secret is shown, and none is written to a file but Apple's own, which goes
# as well.
param(
    [switch] $Request,
    [switch] $Finish,
    [switch] $Check,
    [string] $Issuer,
    [string] $Repository = 'sanderlingbrowser/sanderling',
    [string] $Folder = (Join-Path $env:USERPROFILE 'Downloads')
)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Security
$name = 'Sanderling Mac signing'
$X509 = 'System.Security.Cryptography.X509Certificates'
$CngKey = [System.Security.Cryptography.CngKey]
$requestFile = Join-Path $Folder 'sanderling.certSigningRequest'

if ($Request) {
    if ($CngKey::Exists($name)) { throw "There is a key already. Finish with it, or remove it first." }
    $wishes = New-Object System.Security.Cryptography.CngKeyCreationParameters
    # Otherwise the key could not go into the file that the build needs.
    $wishes.ExportPolicy = 'AllowExport, AllowPlaintextExport'
    $wishes.Parameters.Add((New-Object System.Security.Cryptography.CngProperty 'Length', ([BitConverter]::GetBytes(2048)), 'None'))
    $key = New-Object System.Security.Cryptography.RSACng ($CngKey::Create([System.Security.Cryptography.CngAlgorithm]::Rsa, $name, $wishes))
    $hash = [System.Security.Cryptography.HashAlgorithmName]::SHA256
    $padding = [System.Security.Cryptography.RSASignaturePadding]::Pkcs1
    $made = New-Object "$X509.CertificateRequest" 'CN=Sanderling', $key, $hash, $padding
    $text = [Convert]::ToBase64String($made.CreateSigningRequest(), 'InsertLineBreaks')
    [IO.File]::WriteAllText($requestFile, "-----BEGIN CERTIFICATE REQUEST-----`n$text`n-----END CERTIFICATE REQUEST-----`n")
    Write-Host "The request is in $requestFile"
    return
}
if (-not $Finish -and -not $Check) { throw 'Say -Request, -Check or -Finish.' }

$stored = $CngKey::Open($name)
$key = New-Object System.Security.Cryptography.RSACng $stored
$modulus = [Convert]::ToBase64String($key.ExportParameters($false).Modulus)
$both = $null
# Windows' own filter for *.cer would also take the .certSigningRequest, by its short name.
foreach ($file in Get-ChildItem $Folder -File | Where-Object { $_.Extension -eq '.cer' }) {
    $certificate = New-Object "$X509.X509Certificate2" (, [IO.File]::ReadAllBytes($file.FullName))
    $public = [System.Security.Cryptography.X509Certificates.RSACertificateExtensions]::GetRSAPublicKey($certificate)
    if ($null -eq $public -or [Convert]::ToBase64String($public.ExportParameters($false).Modulus) -ne $modulus) { continue }
    if ($certificate.Subject -notmatch 'CN="?Developer ID Application: ') {
        throw "$($file.Name) is not a Developer ID Application certificate, but $($certificate.Subject)"
    }
    $both = [System.Security.Cryptography.X509Certificates.RSACertificateExtensions]::CopyWithPrivateKey($certificate, $key)
}
if ($null -eq $both) { throw "$Folder has no certificate from Apple for this request." }
$teamKeys = @(Get-ChildItem $Folder -Filter 'AuthKey_*.p8')
if ($teamKeys.Count -ne 1) { throw "$Folder needs exactly one file AuthKey_*.p8, and has $($teamKeys.Count)." }
if ($Issuer -notmatch '^[0-9a-fA-F-]{36}$') { throw 'Say -Issuer with the Issuer ID, which stands above the team keys.' }

$bytes = New-Object byte[] 24
[System.Security.Cryptography.RandomNumberGenerator]::Create().GetBytes($bytes)
$password = [BitConverter]::ToString($bytes).Replace('-', '')
$all = [ordered]@{
    certificate = [Convert]::ToBase64String($both.Export('Pfx', $password))
    password    = $password
    key         = [IO.File]::ReadAllText($teamKeys[0].FullName)
    key_id      = $teamKeys[0].BaseName.Substring('AuthKey_'.Length)
    issuer      = $Issuer
}
$text = ConvertTo-Json $all -Compress
Add-Type -AssemblyName System.Windows.Forms
$data = New-Object System.Windows.Forms.DataObject
$data.SetText([Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($text)))
# Keeps it out of the history of the clipboard, and off other devices.
foreach ($format in 'CanIncludeInClipboardHistory', 'CanUploadToCloudClipboard') {
    $data.SetData($format, (New-Object IO.MemoryStream (, [byte[]](0, 0, 0, 0))))
}
if ($Check) {
    $again = New-Object "$X509.X509Certificate2" ([Convert]::FromBase64String($all.certificate)), $password
    if (-not $again.HasPrivateKey) { throw 'The key did not come along with the certificate.' }
    if (-not $all.key.StartsWith('-----BEGIN PRIVATE KEY-----')) { throw "$($teamKeys[0].Name) is not a key from Apple." }
    Write-Host "All of it fits: $($both.GetNameInfo('SimpleName', $false)), until $($both.NotAfter.ToString('yyyy-MM-dd'))."
    return
}
[System.Windows.Forms.Clipboard]::SetDataObject($data, $true, 10, 100)
Start-Process "https://github.com/$Repository/settings/secrets/actions/new"
Write-Host 'GitHub opens in the browser. There:'
Write-Host '  Name:   MAC_SIGNING'
Write-Host '  Secret: click into the box and press Ctrl+V'
Write-Host '  Then press "Add secret".'
$answer = Read-Host 'When GitHub shows MAC_SIGNING in its list, type yes here and press Enter'
Set-Clipboard ' '
if ($answer.Trim() -ne 'yes') { Write-Host 'Nothing was removed, so this can run again.'; return }
$stored.Delete()
Remove-Item $teamKeys[0].FullName
Remove-Item $requestFile -ErrorAction SilentlyContinue
Write-Host "Done. The certificate is for: $($both.GetNameInfo('SimpleName', $false))"
Write-Host "It ends on $($both.NotAfter.ToString('yyyy-MM-dd'))."
