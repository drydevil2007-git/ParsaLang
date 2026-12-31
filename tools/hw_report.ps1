# Collect the hardware facts ParsaOS drivers care about on a Windows PC.
# Usage: powershell -ExecutionPolicy Bypass -File tools/hw_report.ps1
# Paste the output into the real-hardware issue when reporting a boot test.
Write-Output '=== Firmware / board ==='
try { Write-Output ("SecureBoot: " + (Confirm-SecureBootUEFI)) } catch { Write-Output ("SecureBoot: " + $_.Exception.Message) }
Get-CimInstance Win32_BIOS | Select-Object Manufacturer,Name,SMBIOSBIOSVersion | Format-List | Out-String
Get-CimInstance Win32_BaseBoard | Select-Object Manufacturer,Product | Format-List | Out-String
Write-Output '=== CPU ==='
Get-CimInstance Win32_Processor | Select-Object Name,NumberOfCores,NumberOfLogicalProcessors | Format-List | Out-String
Write-Output '=== GPU ==='
Get-CimInstance Win32_VideoController | ForEach-Object { "$($_.Name) | $($_.PNPDeviceID) | VRAM $([math]::Round($_.AdapterRAM/1MB))MB | Driver $($_.DriverVersion)" }
Write-Output '=== Audio ==='
Get-CimInstance Win32_SoundDevice | ForEach-Object { "$($_.Name) | $($_.PNPDeviceID) | Status $($_.Status)" }
Write-Output '=== USB controllers ==='
Get-CimInstance Win32_USBController | ForEach-Object { "$($_.Name) | $($_.PNPDeviceID) | $($_.Status)" }
Write-Output '=== Disks (removable = candidates for ParsaOS USB) ==='
Get-CimInstance Win32_DiskDrive | ForEach-Object { "$($_.Index): $($_.Model) | $($_.InterfaceType) | $([math]::Round($_.Size/1GB,1))GB | $($_.PNPDeviceID)" }
