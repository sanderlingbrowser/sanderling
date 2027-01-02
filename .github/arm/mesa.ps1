# Gets Mesa for ARM, which draws without a graphics card, and makes it the driver of this machine
# for OpenGL and Vulkan. Its files are in the folder that the variable MESA names afterwards.
$ErrorActionPreference = 'Stop'
$from = Join-Path (Split-Path (msys2 -c 'cygpath -w /clangarm64/bin')) 'bin'
$to = 'C:\mesa'
New-Item $to -ItemType Directory -Force | Out-Null
foreach ($name in 'opengl32', 'libgallium_wgl', 'vulkan_lvp', 'libLLVM-*', 'libSPIRV-Tools', 'libsystre-*', 'libtre-*', 'libz-*', 'libzstd', 'libc++', 'libunwind', 'libffi-*', 'libxml2-*', 'libiconv-*', 'libintl-*', 'libwinpthread-*', 'libspirv_to_dxil', 'libLLVMSPIRVLib*', 'libclang-cpp') {
  Copy-Item (Join-Path $from "$name.dll") $to -ErrorAction SilentlyContinue
}
$icd = Get-Content -Raw (Join-Path (Split-Path $from) 'share\vulkan\icd.d\lvp_icd.aarch64.json') | ConvertFrom-Json
$icd.ICD.library_path = "$to\vulkan_lvp.dll"
$icd | ConvertTo-Json | Set-Content "$to\lvp.json"
$drivers = 'HKLM:\SOFTWARE\Khronos\Vulkan\Drivers'
New-Item $drivers -Force | Out-Null
New-ItemProperty $drivers -Name "$to\lvp.json" -Value 0 -PropertyType DWord -Force | Out-Null
# A process in the sandbox prefers the opengl32.dll of Windows, which finds drivers in the registry.
$driver = 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion\OpenGLDrivers\MSOGL'
New-Item $driver -Force | Out-Null
New-ItemProperty $driver -Name DLL -Value "$to\libgallium_wgl.dll" -PropertyType String -Force | Out-Null
foreach ($name in @{ DriverVersion = 1; Flags = 1; Version = 2 }.GetEnumerator()) {
  New-ItemProperty $driver -Name $name.Key -Value $name.Value -PropertyType DWord -Force | Out-Null
}
# It may read the folders of real drivers, but not this one.
icacls $to /grant '*S-1-15-2-1:(OI)(CI)RX' '*S-1-15-2-2:(OI)(CI)RX' /T /Q
Get-ChildItem $to | Format-Table Name, Length
"MESA=$to" >> $env:GITHUB_ENV
'GALLIUM_DRIVER=llvmpipe' >> $env:GITHUB_ENV
'SANDERLING_USAGE=0' >> $env:GITHUB_ENV
# Mesa's usual way of drawing, llvmpipe, makes machine code that now and then reads from a wrong address on ARM:
# 20 of 84 runs of the film test ended there. softpipe makes none: 0 of 88.
'GALLIUM_DRIVER=softpipe' | Out-File $env:GITHUB_ENV -Append
