!macro NSIS_HOOK_PREINSTALL
  ; Wait for the exact installed binary to be released before replacing it.
  ${If} ${FileExists} "$INSTDIR\resources\adb.exe"
    !insertmacro CheckIfAppIsRunning "$INSTDIR\resources\adb.exe" "Continuum's bundled ADB"
  ${EndIf}
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  ${If} ${FileExists} "$INSTDIR\resources\adb.exe"
    !insertmacro CheckIfAppIsRunning "$INSTDIR\resources\adb.exe" "Continuum's bundled ADB"
  ${EndIf}
!macroend
