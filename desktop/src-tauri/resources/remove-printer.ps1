param(
    [int]$LocalPort = 19100,
    [string]$PrinterName = "Brother DCP-7195DW (远程)"
)

$ErrorActionPreference = "SilentlyContinue"
$portName = "PRINTER_RELAY_$LocalPort"

if (Get-Printer -Name $PrinterName) {
    Remove-Printer -Name $PrinterName
}
Start-Sleep -Milliseconds 400
if (Get-PrinterPort -Name $portName) {
    Remove-PrinterPort -Name $portName
}
