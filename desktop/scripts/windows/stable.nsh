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

; The Electron setup's Explorer command. The native app opens each picture as
; a document of its own, so it must not promise to combine them.
!macro evbRemoveCombine
  DeleteRegKey HKCU "Software\Classes\SystemFileAssociations\image\shell\EVBViewer.CombineToPdf"
!macroend

!macro customInstall
  ; A repair for all users can run for another administrator, whose own version
  ; keeps its command.
  ReadRegStr $R0 HKCU "Software\Classes\SystemFileAssociations\image\shell\EVBViewer.CombineToPdf\command" ""
  ${if} $evbRepair == "false"
  ${orIf} $installMode != "all"
  ${orIf} $R0 == '"$INSTDIR\${APP_EXECUTABLE_FILENAME}" %*'
    !insertmacro evbRemoveCombine
  ${endIf}
  WriteRegStr SHELL_CONTEXT "Software\${APP_ID}\Capabilities" "ApplicationName" "${PRODUCT_NAME}"
  WriteRegStr SHELL_CONTEXT "Software\${APP_ID}\Capabilities" "ApplicationDescription" "${PRODUCT_NAME}"
  WriteRegStr SHELL_CONTEXT "Software\RegisteredApplications" "${PRODUCT_NAME}" "Software\${APP_ID}\Capabilities"
  !insertmacro evbCapability pdf
  !insertmacro evbCapability djvu
  !insertmacro evbCapability djv
  !insertmacro evbCapability jp2
!macroend

!macro customUnInstall
  !insertmacro evbCancelRepair
  !insertmacro evbRemoveCombine
  DeleteRegValue SHELL_CONTEXT "Software\RegisteredApplications" "${PRODUCT_NAME}"
  DeleteRegKey SHELL_CONTEXT "Software\${APP_ID}\Capabilities"
!macroend
