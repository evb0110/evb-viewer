; The native EVB Viewer setup. It upgrades the Electron app in place, so it
; keeps that app's running-app check and adds what the native app needs.
; electron-builder registers the file types itself, from fileAssociations in
; electron-builder.yml, under the class names the Electron setup used. A
; user's default app is stored under those names and survives the update.
!define EVB_NATIVE
!include "${__FILEDIR__}\..\..\..\build\installer.nsh"

; The app needs Windows 10 version 1803. The update file has the same limit
; (windowsFloor in nativeArtifacts.ts), so only a download gets this far.
!macro customInit
  ReadRegStr $R0 HKLM "SOFTWARE\Microsoft\Windows NT\CurrentVersion" "CurrentBuildNumber"
  ${if} $R0 < 17134
    MessageBox MB_OK|MB_ICONSTOP "${PRODUCT_NAME} ${VERSION} requires Windows 10 version 1803 or later. Nothing was installed." /SD IDOK
    SetErrorLevel 1
    Quit
  ${endIf}
  !insertmacro evbLeaveFolder
!macroend

; Settings > Default apps lists the app under this name.
!macro evbCapability EXT
  WriteRegStr SHELL_CONTEXT "Software\${APP_ID}\Capabilities\FileAssociations" ".${EXT}" "${EXT}"
!macroend

!macro customInstall
  ; The Explorer command on pictures. Explorer starts the app once for each
  ; selected picture; --combine makes them one list. The Electron app ignores the
  ; option, so going back stays possible. It is written where this installation is
  ; registered. For all users, the current user can be the administrator who
  ; confirmed, so of that user's commands only one for this installation goes:
  ; it would hide the new one.
  ${if} $installMode == "all"
    !insertmacro evbRemoveCombine HKCU "$INSTDIR"
  ${endIf}
  WriteRegStr SHELL_CONTEXT "${EVB_COMBINE_KEY}" "" "Combine into PDF with EVB Viewer"
  WriteRegStr SHELL_CONTEXT "${EVB_COMBINE_KEY}" "Icon" "$INSTDIR\${APP_EXECUTABLE_FILENAME},0"
  WriteRegStr SHELL_CONTEXT "${EVB_COMBINE_KEY}" "MultiSelectModel" "Player"
  WriteRegStr SHELL_CONTEXT "${EVB_COMBINE_KEY}\command" "" '"$INSTDIR\${APP_EXECUTABLE_FILENAME}" --combine "%1"'
  WriteRegStr SHELL_CONTEXT "Software\${APP_ID}\Capabilities" "ApplicationName" "${PRODUCT_NAME}"
  WriteRegStr SHELL_CONTEXT "Software\${APP_ID}\Capabilities" "ApplicationDescription" "${PRODUCT_NAME}"
  WriteRegStr SHELL_CONTEXT "Software\RegisteredApplications" "${PRODUCT_NAME}" "Software\${APP_ID}\Capabilities"
  !insertmacro evbCapability pdf
  !insertmacro evbCapability djvu
  !insertmacro evbCapability djv
  !insertmacro evbCapability jp2
!macroend

; Reverts a redirected EVBViewerNext ProgID on uninstall when it points at this
; Stable folder: restores Next's saved command if that Next executable still
; exists, otherwise removes our HKCU redirect so no broken command remains.
!macro evbRemoveTransferredProgId EXT
  ReadRegStr $R0 HKCU "Software\Classes\EVBViewerNext.${EXT}\shell\open\command" ""
  StrCpy $R1 '"$INSTDIR\${APP_EXECUTABLE_FILENAME}"'
  StrLen $R2 $R1
  StrCpy $R0 $R0 $R2
  ${if} $R0 == $R1
    ReadRegStr $R3 HKCU "Software\Classes\EVBViewerNext.${EXT}" "EVBPreviousNextExe"
    ReadRegStr $R4 HKCU "Software\Classes\EVBViewerNext.${EXT}" "EVBPreviousNextCommand"
    ${if} $R3 != ""
    ${andIf} $R4 != ""
    ${andIf} ${FileExists} "$R3"
      WriteRegStr HKCU "Software\Classes\EVBViewerNext.${EXT}\shell\open\command" "" "$R4"
      WriteRegStr HKCU "Software\Classes\EVBViewerNext.${EXT}\DefaultIcon" "" "$R3,0"
      DeleteRegValue HKCU "Software\Classes\EVBViewerNext.${EXT}" "FriendlyAppName"
      DeleteRegValue HKCU "Software\Classes\EVBViewerNext.${EXT}" "EVBPreviousNextExe"
      DeleteRegValue HKCU "Software\Classes\EVBViewerNext.${EXT}" "EVBPreviousNextCommand"
      DeleteRegKey HKCU "Software\Classes\EVBViewerNext.${EXT}\Application"
    ${else}
      DeleteRegKey HKCU "Software\Classes\EVBViewerNext.${EXT}"
    ${endIf}
  ${endIf}
!macroend

!macro customUnInstall
  !insertmacro evbCancelRepair
  !insertmacro evbRemoveCombine SHELL_CONTEXT "$INSTDIR"
  !insertmacro evbRemoveCombine HKCU "$INSTDIR"
  ${ifNot} ${isUpdated}
    !insertmacro evbRemoveTransferredProgId pdf
    !insertmacro evbRemoveTransferredProgId djvu
    !insertmacro evbRemoveTransferredProgId djv
    System::Call 'shell32::SHChangeNotify(i 0x08000000, i 0, p 0, p 0)'
  ${endIf}
  DeleteRegValue SHELL_CONTEXT "Software\RegisteredApplications" "${PRODUCT_NAME}"
  DeleteRegKey SHELL_CONTEXT "Software\${APP_ID}\Capabilities"
!macroend
