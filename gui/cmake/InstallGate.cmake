# SPDX-License-Identifier: GPL-3.0-or-later

function(refgui_add_install_gate)
	if(NOT WIN32 OR NOT CMAKE_CXX_COMPILER_ID STREQUAL "MSVC")
		message(FATAL_ERROR "The Windows startup guard requires MSVC (x64 or ARM64)")
	endif()
	if(MSVC_CXX_ARCHITECTURE_ID STREQUAL "x64")
		set(triple x86_64-pc-windows-msvc)
	elseif(MSVC_CXX_ARCHITECTURE_ID STREQUAL "ARM64")
		set(triple aarch64-pc-windows-msvc)
	else()
		message(FATAL_ERROR "Unsupported MSVC target: ${MSVC_CXX_ARCHITECTURE_ID}")
	endif()
	if(DEFINED REF_GUI_RUST_TARGET AND NOT REF_GUI_RUST_TARGET STREQUAL triple)
		message(FATAL_ERROR "Expected ${REF_GUI_RUST_TARGET}, but MSVC targets ${triple}")
	endif()

	# Check the selected Qt libraries, not the architecture of the host tools.
	if(TARGET Qt6::Core)
		set(CMAKE_TRY_COMPILE_TARGET_TYPE EXECUTABLE)
		set(CMAKE_TRY_COMPILE_CONFIGURATION Release)
		try_compile(qt_matches SOURCE_FROM_CONTENT qt_target.cpp [=[
			#include <QtCore/qtversion.h>
			int main() { return qVersion()[0]; }
		]=] COMPILE_DEFINITIONS /permissive- /Zc:__cplusplus
			LINK_LIBRARIES Qt6::Core NO_CACHE OUTPUT_VARIABLE log)
		if(NOT qt_matches)
			message(FATAL_ERROR "Cannot link Qt6::Core for ${triple}: ${log}")
		endif()
	endif()

	find_program(REFGUI_CARGO cargo REQUIRED)
	get_filename_component(root "${CMAKE_CURRENT_FUNCTION_LIST_DIR}/../.." ABSOLUTE)
	set(target_dir "${CMAKE_CURRENT_BINARY_DIR}/install-gate")
	set(archive "${target_dir}/${triple}/release/ref_win_install.lib")
	# Cargo owns dependency tracking, including fixture cfg and compile-time env values.
	add_custom_target(refgui_build_install_gate
		COMMAND "${REFGUI_CARGO}" rustc --locked --release --target "${triple}"
			--target-dir "${target_dir}" -p ref-win-install --lib --crate-type staticlib
			-- --print=native-static-libs
		WORKING_DIRECTORY "${root}"
		BYPRODUCTS "${archive}"
		VERBATIM
	)
	add_library(refgui_install_gate STATIC IMPORTED)
	set_property(TARGET refgui_install_gate PROPERTY IMPORTED_LOCATION "${archive}")
	add_dependencies(refgui_install_gate refgui_build_install_gate)
	# SDK imports for Rust std and the Windows APIs used by ref-win-install.
	target_link_libraries(refgui_install_gate INTERFACE
		advapi32 bcrypt dbghelp kernel32 ntdll ole32 oleaut32 runtimeobject
		shell32 shlwapi synchronization user32 userenv ws2_32
	)
	# Treat conflicting default CRTs and library machine types as errors.
	target_link_options(refgui_install_gate INTERFACE /WX:4098,4272)
endfunction()

# Keep the portable GUI and standalone Setup probe on the same app-local CRT.
function(refgui_msvc_runtime output)
	if(DEFINED ENV{VCToolsRedistDir})
		file(TO_CMAKE_PATH "$ENV{VCToolsRedistDir}" MSVC_REDIST_DIR)
	endif()
	set(CMAKE_INSTALL_SYSTEM_RUNTIME_LIBS_SKIP TRUE)
	include(InstallRequiredSystemLibraries)

	string(TOLOWER "${MSVC_CXX_ARCHITECTURE_ID}" arch)
	set(crt "${MSVC_REDIST_DIR}/${arch}/Microsoft.VC${MSVC_TOOLSET_VERSION}.CRT")
	if(NOT "${crt}/vcruntime140.dll" IN_LIST CMAKE_INSTALL_SYSTEM_RUNTIME_LIBS)
		message(FATAL_ERROR "Expected Visual C++ runtime in ${crt}")
	endif()
	message(STATUS "Visual C++ runtime: ${crt}")

	# The arm64 redist also ships the x64/ARM64EC FH4 helper. Native ARM64 does not import it.
	if(arch STREQUAL "arm64")
		list(REMOVE_ITEM CMAKE_INSTALL_SYSTEM_RUNTIME_LIBS "${crt}/vcruntime140_1.dll")
	endif()
	set(${output} "${CMAKE_INSTALL_SYSTEM_RUNTIME_LIBS}" PARENT_SCOPE)
endfunction()
