; electron-builder's default running-app check stops and eventually force-kills
; processes from the installation directory. EVB Viewer must finish its own
; save and worker shutdown pipeline, so upgrades wait or abort instead.
!macro customCheckAppRunning
  ; A customCheckAppRunning macro is expanded without electron-builder's
  ; private getProcessInfo.nsh include or process-id variable. Keep this macro
  ; self-contained and rely only on the public nsProcess plugin that the NSIS
  ; template always loads.
  StrCpy $R1 0

  evb_check_app_running:
    ${nsProcess::FindProcess} "${APP_EXECUTABLE_FILENAME}" $R0
    ${if} $R0 == 0
      ${if} ${isUpdated}
        IntOp $R1 $R1 + 1
        IntCmp $R1 30 evb_update_app_still_running 0 evb_update_app_still_running
        Sleep 1000
        Goto evb_check_app_running

        evb_update_app_still_running:
          Abort '"${PRODUCT_NAME}" did not finish shutting down. The update was not installed.'
      ${else}
        ${if} ${Silent}
          Abort 'Close "${PRODUCT_NAME}" before installing this update.'
        ${else}
          MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION \
            'Close "${PRODUCT_NAME}", then choose Retry. The installer will not force-close the app because it may still be saving documents.' \
            IDRETRY evb_check_app_running
          Quit
        ${endIf}
      ${endIf}
    ${endIf}
!macroend

; Next shares the graceful shutdown check but never owns the Electron shell command.
; desktop/scripts/windows/stable.nsh brings the native app's own hooks.
!ifndef EVB_NATIVE
!if "${APP_ID}" == "com.evb.viewer"
!macro customInstall
  WriteRegStr HKCU "Software\Classes\SystemFileAssociations\image\shell\EVBViewer.CombineToPdf" "" "Combine into PDF with EVB Viewer"
  WriteRegStr HKCU "Software\Classes\SystemFileAssociations\image\shell\EVBViewer.CombineToPdf" "Icon" "$INSTDIR\${APP_EXECUTABLE_FILENAME},0"
  WriteRegStr HKCU "Software\Classes\SystemFileAssociations\image\shell\EVBViewer.CombineToPdf" "MultiSelectModel" "Player"
  WriteRegStr HKCU "Software\Classes\SystemFileAssociations\image\shell\EVBViewer.CombineToPdf\command" "" '"$INSTDIR\${APP_EXECUTABLE_FILENAME}" %*'
!macroend

!macro customUnInstall
  DeleteRegKey HKCU "Software\Classes\SystemFileAssociations\image\shell\EVBViewer.CombineToPdf"
!macroend
!else
; Next is offered under Open with and in Settings > Default apps. It never
; writes a type's default class, so Stable and other viewers keep theirs.
; The types match fileAssociations in electron-builder.yml.
!macro evbNextType ACTION EXT NAME
  !if "${ACTION}" == "add"
    WriteRegStr SHELL_CONTEXT "Software\Classes\EVBViewerNext.${EXT}" "" "${NAME}"
    WriteRegStr SHELL_CONTEXT "Software\Classes\EVBViewerNext.${EXT}\DefaultIcon" "" "$INSTDIR\${APP_EXECUTABLE_FILENAME},0"
    WriteRegStr SHELL_CONTEXT "Software\Classes\EVBViewerNext.${EXT}\shell\open\command" "" '"$INSTDIR\${APP_EXECUTABLE_FILENAME}" "%1"'
    WriteRegNone SHELL_CONTEXT "Software\Classes\.${EXT}\OpenWithProgids" "EVBViewerNext.${EXT}"
    WriteRegStr SHELL_CONTEXT "Software\${APP_ID}\Capabilities\FileAssociations" ".${EXT}" "EVBViewerNext.${EXT}"
  !else
    DeleteRegKey SHELL_CONTEXT "Software\Classes\EVBViewerNext.${EXT}"
    DeleteRegValue SHELL_CONTEXT "Software\Classes\.${EXT}\OpenWithProgids" "EVBViewerNext.${EXT}"
  !endif
!macroend

!macro evbNextTypes ACTION
  !insertmacro evbNextType ${ACTION} pdf "PDF Document"
  !insertmacro evbNextType ${ACTION} djvu "DjVu Document"
  !insertmacro evbNextType ${ACTION} djv "DjVu Document"
  !insertmacro evbNextType ${ACTION} jp2 "JPEG 2000 Image"
  System::Call 'shell32::SHChangeNotify(i 0x08000000, i 0, i 0, i 0)'
!macroend

!macro customInstall
  WriteRegStr SHELL_CONTEXT "Software\${APP_ID}\Capabilities" "ApplicationName" "${PRODUCT_NAME}"
  WriteRegStr SHELL_CONTEXT "Software\${APP_ID}\Capabilities" "ApplicationDescription" "${PRODUCT_NAME}"
  WriteRegStr SHELL_CONTEXT "Software\RegisteredApplications" "${PRODUCT_NAME}" "Software\${APP_ID}\Capabilities"
  !insertmacro evbNextTypes add
!macroend

!macro customUnInstall
  DeleteRegValue SHELL_CONTEXT "Software\RegisteredApplications" "${PRODUCT_NAME}"
  DeleteRegKey SHELL_CONTEXT "Software\${APP_ID}"
  !insertmacro evbNextTypes remove
!macroend
!endif
!endif
