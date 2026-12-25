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

; A power cut can stop an update after the old version is removed. Setup
; therefore leaves an entry that runs it again at the next sign-in, and removes
; the entry when the new version is complete. Windows keeps an entry whose name
; starts with "!" until its command has ended, so a second cut is covered too.
!define EVB_REPAIR_KEY "Software\${APP_GUID}-setup"
!define EVB_REPAIR_ENTRY "!${APP_GUID}-setup"
!define EVB_REPAIR_ARGUMENTS "--evb-repair --updated /S"
!define EVB_RUN_ONCE "Software\Microsoft\Windows\CurrentVersion\RunOnce"

; Flushing a root key itself need not reach the file that holds its subkeys.
!macro evbFlushKey ROOT KEY
  System::Call 'advapi32::RegOpenKeyEx(p ${ROOT}, t "${KEY}", i 0, i 0x20019, *p 0 .R3)'
  System::Call 'advapi32::RegFlushKey(p R3)'
  System::Call 'advapi32::RegCloseKey(p R3)'
!macroend

!macro evbFlushRegistry
  ${if} $installMode == "all"
    !insertmacro evbFlushKey 0x80000002 "Software"
  ${else}
    !insertmacro evbFlushKey 0x80000001 "Software"
    !insertmacro evbFlushKey 0x80000001 "Software\Classes"
  ${endIf}
!macroend

!macro evbForgetRepair
  DeleteRegValue SHELL_CONTEXT "${EVB_RUN_ONCE}" "${EVB_REPAIR_ENTRY}"
  DeleteRegKey SHELL_CONTEXT "${EVB_REPAIR_KEY}"
  !insertmacro evbFlushRegistry
!macroend

; Setup for all users also replaces the version of the current user.
!macro evbReadOldVersion VAR
  ReadRegStr ${VAR} SHELL_CONTEXT "${UNINSTALL_REGISTRY_KEY}" DisplayVersion
  ${if} ${VAR} == ""
  ${andIf} $installMode == "all"
    ReadRegStr ${VAR} HKCU "${UNINSTALL_REGISTRY_KEY}" DisplayVersion
  ${endIf}
!macroend

!macro customBeforeReplace
  !insertmacro evbReadOldVersion $R0
  ${if} $R0 != ""
    StrCpy $R1 "/currentuser"
    ${if} $installMode == "all"
      StrCpy $R1 "/allusers"
    ${endIf}
    StrCpy $R2 '"$EXEPATH" ${EVB_REPAIR_ARGUMENTS} $R1'
    StrLen $R3 $R2
    ; Windows ignores a longer entry.
    ${if} $R3 >= 260
      GetFullPathName /SHORT $R2 "$EXEPATH"
      StrCpy $R2 '"$R2" ${EVB_REPAIR_ARGUMENTS} $R1'
      StrLen $R3 $R2
    ${endIf}
    ReadRegStr $R1 SHELL_CONTEXT "${INSTALL_REGISTRY_KEY}" InstallLocation
    WriteRegStr SHELL_CONTEXT "${EVB_REPAIR_KEY}" Folder "$INSTDIR"
    WriteRegStr SHELL_CONTEXT "${EVB_REPAIR_KEY}" OldFolder "$R1"
    WriteRegStr SHELL_CONTEXT "${EVB_REPAIR_KEY}" From "$R0"
    ${if} $R3 < 260
      WriteRegStr SHELL_CONTEXT "${EVB_RUN_ONCE}" "${EVB_REPAIR_ENTRY}" "$R2"
    ${endIf}
    !insertmacro evbFlushRegistry
  ${endIf}
!macroend

; A cut can leave a part of the old version without its uninstaller. Only the
; old version's own folder is emptied, never another one the user has chosen.
!macro customBeforePlace
  ReadRegStr $R0 SHELL_CONTEXT "${EVB_REPAIR_KEY}" OldFolder
  ${if} $R0 != ""
  ${andIf} $R0 == $INSTDIR
    RMDir /r "$INSTDIR"
  ${endIf}
!macroend

!macro customReplaceFailed
  ; The old uninstaller puts its files back when it fails, and removes its
  ; entry only after the files are gone.
  !insertmacro evbReadOldVersion $R1
  ${if} $R1 != ""
    !insertmacro evbForgetRepair
  ${endIf}
!macroend

!macro customAfterReplace
  Push "$INSTDIR"
  Call flushDirectory
  !insertmacro evbFlushRegistry
  !insertmacro evbForgetRepair
!macroend

; Belongs into customInit.
!macro evbResumeRepair
  ${GetParameters} $R0
  ClearErrors
  ${GetOptions} $R0 "--evb-repair" $R1
  ${ifNot} ${errors}
    ReadRegStr $R0 SHELL_CONTEXT "${EVB_REPAIR_KEY}" Folder
    ReadRegStr $R1 SHELL_CONTEXT "${EVB_REPAIR_KEY}" From
    ReadRegStr $R2 SHELL_CONTEXT "${UNINSTALL_REGISTRY_KEY}" DisplayVersion
    ; Any other version was installed after the cut and stays.
    ${if} $R2 != ""
    ${andIf} $R2 != $R1
    ${andIf} $R2 != "${VERSION}"
      StrCpy $R0 ""
    ${endIf}
    ${if} $R0 == ""
      !insertmacro evbForgetRepair
      !insertmacro quitSuccess
    ${endIf}
    StrCpy $INSTDIR "$R0"
    ; Setup for all users reads the folder again. The old version's uninstaller
    ; needs its own folder, if that is still registered.
    ReadRegStr $R1 SHELL_CONTEXT "${INSTALL_REGISTRY_KEY}" InstallLocation
    ${if} $R1 == ""
      WriteRegStr SHELL_CONTEXT "${INSTALL_REGISTRY_KEY}" InstallLocation "$R0"
    ${endIf}
  ${endIf}
!macroend

; Belongs into customUnInstall. What the user removes must not come back.
!macro evbCancelRepair
  ${ifNot} ${isUpdated}
    !insertmacro evbForgetRepair
    RMDir /r "$INSTDIR.new-version"
  ${endIf}
!macroend

; Next shares the graceful shutdown check but never owns the Electron shell command.
; desktop/scripts/windows/stable.nsh brings the native app's own hooks.
!ifndef EVB_NATIVE
!macro customInit
  !insertmacro evbResumeRepair
!macroend

!if "${APP_ID}" == "com.evb.viewer"
!macro customInstall
  WriteRegStr HKCU "Software\Classes\SystemFileAssociations\image\shell\EVBViewer.CombineToPdf" "" "Combine into PDF with EVB Viewer"
  WriteRegStr HKCU "Software\Classes\SystemFileAssociations\image\shell\EVBViewer.CombineToPdf" "Icon" "$INSTDIR\${APP_EXECUTABLE_FILENAME},0"
  WriteRegStr HKCU "Software\Classes\SystemFileAssociations\image\shell\EVBViewer.CombineToPdf" "MultiSelectModel" "Player"
  WriteRegStr HKCU "Software\Classes\SystemFileAssociations\image\shell\EVBViewer.CombineToPdf\command" "" '"$INSTDIR\${APP_EXECUTABLE_FILENAME}" %*'
!macroend

!macro customUnInstall
  !insertmacro evbCancelRepair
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
  !insertmacro evbCancelRepair
  DeleteRegValue SHELL_CONTEXT "Software\RegisteredApplications" "${PRODUCT_NAME}"
  DeleteRegKey SHELL_CONTEXT "Software\${APP_ID}"
  !insertmacro evbNextTypes remove
!macroend
!endif
!endif
