# SPDX-License-Identifier: GPL-3.0-or-later
# Run at install time on Linux after the deploy step, with REF_GUI_DEPLOY_ROOT set to the
# install folder. Rewrites missing or build-machine-absolute RUNPATH entries on deployed shared
# libraries (such as KF6::SyntaxHighlighting and its QML plugin) to $ORIGIN-relative paths into
# lib/, so the package is self-contained on clean machines where REF_DEPS_DIR does not exist.

find_program(PATCHELF_EXECUTABLE patchelf)
if(NOT PATCHELF_EXECUTABLE)
	message(FATAL_ERROR "patchelf is required to fix Linux RPATHs in ${REF_GUI_DEPLOY_ROOT}")
endif()

set(lib_dir "${REF_GUI_DEPLOY_ROOT}/lib")
file(GLOB_RECURSE shared_libs LIST_DIRECTORIES false
	"${REF_GUI_DEPLOY_ROOT}/lib/*.so"
	"${REF_GUI_DEPLOY_ROOT}/lib/*.so.*"
	"${REF_GUI_DEPLOY_ROOT}/plugins/*.so"
	"${REF_GUI_DEPLOY_ROOT}/plugins/*.so.*"
	"${REF_GUI_DEPLOY_ROOT}/qml/*.so"
	"${REF_GUI_DEPLOY_ROOT}/qml/*.so.*"
)

foreach(lib IN LISTS shared_libs)
	if(IS_SYMLINK "${lib}")
		continue()
	endif()
	file(READ "${lib}" elf_magic LIMIT 4 HEX)
	if(NOT elf_magic STREQUAL "7f454c46")
		continue()
	endif()

	execute_process(
		COMMAND "${PATCHELF_EXECUTABLE}" --print-rpath "${lib}"
		RESULT_VARIABLE print_rc
		OUTPUT_VARIABLE current_rpath
		ERROR_VARIABLE print_err
		OUTPUT_STRIP_TRAILING_WHITESPACE
	)
	if(NOT print_rc EQUAL 0)
		message(FATAL_ERROR "patchelf --print-rpath failed for ${lib}: ${print_err}")
	endif()

	set(needs_rewrite FALSE)
	if(current_rpath STREQUAL "")
		set(needs_rewrite TRUE)
	elseif(current_rpath MATCHES "(^|:)/")
		set(needs_rewrite TRUE)
	endif()
	if(NOT needs_rewrite)
		continue()
	endif()

	get_filename_component(lib_parent "${lib}" DIRECTORY)
	file(RELATIVE_PATH rel_to_lib "${lib_parent}" "${lib_dir}")
	if(rel_to_lib STREQUAL "")
		set(target_rpath "$ORIGIN")
	else()
		set(target_rpath "$ORIGIN/${rel_to_lib}")
	endif()

	execute_process(
		COMMAND "${PATCHELF_EXECUTABLE}" --set-rpath "${target_rpath}" "${lib}"
		RESULT_VARIABLE set_rc
		ERROR_VARIABLE set_err
	)
	if(NOT set_rc EQUAL 0)
		message(FATAL_ERROR "patchelf --set-rpath ${target_rpath} failed for ${lib}: ${set_err}")
	endif()
endforeach()
