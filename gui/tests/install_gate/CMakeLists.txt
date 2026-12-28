# SPDX-License-Identifier: GPL-3.0-or-later
cmake_minimum_required(VERSION 3.25)

if(CMAKE_CURRENT_SOURCE_DIR STREQUAL CMAKE_SOURCE_DIR)
	project(refgui-gate-probe LANGUAGES CXX)
	include("${CMAKE_CURRENT_LIST_DIR}/../../cmake/InstallGate.cmake")
	refgui_add_install_gate()
	enable_testing()

	# Only the standalone Setup fixture needs a private copy of the redistributable.
	set(CMAKE_INSTALL_SYSTEM_RUNTIME_LIBS_SKIP TRUE)
	include(InstallRequiredSystemLibraries)
	if(NOT CMAKE_INSTALL_SYSTEM_RUNTIME_LIBS)
		message(FATAL_ERROR "No Visual C++ runtime DLLs found for ${MSVC_CXX_ARCHITECTURE_ID}")
	endif()
	file(COPY ${CMAKE_INSTALL_SYSTEM_RUNTIME_LIBS} DESTINATION "${CMAKE_CURRENT_BINARY_DIR}/crt")
endif()

add_executable(tst_install_gate WIN32 ../tst_install_gate.cpp)
set_target_properties(tst_install_gate PROPERTIES AUTOMOC OFF AUTOUIC OFF AUTORCC OFF)
target_compile_features(tst_install_gate PRIVATE cxx_std_17)
target_link_libraries(tst_install_gate PRIVATE refgui_install_gate)
add_test(NAME tst_install_gate COMMAND tst_install_gate --self-test)
