<#
.SYNOPSIS
  Prints the SHA-256 (64 lowercase hex) of the leaf certificate's DER
  SubjectPublicKeyInfo: the "signer pin" MeshDesk checks. PowerShell 7.
.PARAMETER Path
  A signed .exe (Authenticode leaf certificate) or a .cer/.crt file.
#>
param([Parameter(Mandatory, Position = 0)][string]$Path)
$ErrorActionPreference = 'Stop'

$item = Get-Item -LiteralPath $Path
if ($item.Extension -in '.cer', '.crt') {
    $cert = [System.Security.Cryptography.X509Certificates.X509Certificate2]::new($item.FullName)
}
else {
    $cert = (Get-AuthenticodeSignature -LiteralPath $item.FullName).SignerCertificate
    if ($null -eq $cert) { throw "$Path has no Authenticode signer certificate" }
}
$spki = $cert.PublicKey.ExportSubjectPublicKeyInfo()
$hash = [System.Security.Cryptography.SHA256]::HashData($spki)
-join ($hash | ForEach-Object { $_.ToString('x2') })
