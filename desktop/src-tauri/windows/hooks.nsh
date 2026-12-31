!macro NSIS_HOOK_POSTINSTALL
  DetailPrint "正在自动安装 Brother 打印驱动与本地虚拟打印端口..."
  nsExec::ExecToLog 'powershell.exe -NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File "$INSTDIR\resources\setup-printer.ps1" -ResourceDir "$INSTDIR\resources" -LogFile "$TEMP\printer-relay-install.log"'
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  DetailPrint "正在清理远程打印端口..."
  nsExec::ExecToLog 'powershell.exe -NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File "$INSTDIR\resources\remove-printer.ps1"'
!macroend
