# PhoneCam Windows 10/11 DirectShow Virtual Camera DLL (zero external BaseClasses dependency)

set(DSHOW_VCAM_SOURCES
    dllmain.cpp
    phonecam_dshow_camera.cpp
    ${CMAKE_CURRENT_SOURCE_DIR}/../shared/src/frame_shm.cpp
    ${CMAKE_CURRENT_SOURCE_DIR}/../shared/src/nv12.cpp
)

add_library(PhoneCamDirectShowCam SHARED ${DSHOW_VCAM_SOURCES} directshow_camera.def)

target_include_directories(PhoneCamDirectShowCam PRIVATE
    ${CMAKE_CURRENT_SOURCE_DIR}
    ${CMAKE_CURRENT_SOURCE_DIR}/../shared/include
    ${CMAKE_CURRENT_SOURCE_DIR}/../virtual-camera
)

# Strictly standard Windows / DirectShow SDK libraries only — NO mfsensorgroup.lib!
target_link_libraries(PhoneCamDirectShowCam PRIVATE
    ole32.lib
    oleaut32.lib
    strmiids.lib
    advapi32.lib
    uuid.lib
)

set_target_properties(PhoneCamDirectShowCam PROPERTIES
    OUTPUT_NAME "PhoneCamDirectShowCam"
    PREFIX ""
)
