# Adapted from an early version of LightBlueCube/qutie
cmake_minimum_required(VERSION 3.25)

# The GUI is versioned with the rest of ref: the workspace version in the root Cargo.toml.
set(REF_CARGO_TOML "${CMAKE_CURRENT_SOURCE_DIR}/../Cargo.toml")
file(STRINGS "${REF_CARGO_TOML}" REF_VERSION_LINE REGEX "^version = \"[0-9.]+\"$" LIMIT_COUNT 1)
if(NOT REF_VERSION_LINE MATCHES "\"([0-9.]+)\"")
	message(FATAL_ERROR "No workspace version found in ${REF_CARGO_TOML}")
endif()
set_property(DIRECTORY APPEND PROPERTY CMAKE_CONFIGURE_DEPENDS "${REF_CARGO_TOML}")

project(ref-gui VERSION ${CMAKE_MATCH_1} LANGUAGES C CXX)
set(REF_GUI_DISPLAY_VERSION "${PROJECT_VERSION}-dev" CACHE STRING "Display version shown in About/CLI (e.g. 0.2.6-rc.4)")
if(REF_GUI_DISPLAY_VERSION STREQUAL "")
	set(REF_GUI_DISPLAY_VERSION "${PROJECT_VERSION}-dev")
endif()

set(CMAKE_CXX_STANDARD 23)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_CXX_EXTENSIONS OFF)
set(CMAKE_EXPORT_COMPILE_COMMANDS ON)
set(QT_QML_GENERATE_QMLLS_INI ON)

option(REF_GUI_BUILD_TESTS "Build the ref-gui test suite" ON)

# 6.10 is the floor imposed by KSyntaxHighlighting.
set(REFGUI_QT_MIN 6.10)
set(REFGUI_QT_COMPONENTS Core Gui Network WebSockets Qml Quick QuickControls2 Svg LinguistTools)
if(REF_GUI_BUILD_TESTS)
	list(APPEND REFGUI_QT_COMPONENTS Test)
endif()
find_package(Qt6 ${REFGUI_QT_MIN} REQUIRED COMPONENTS ${REFGUI_QT_COMPONENTS})
if(UNIX AND NOT APPLE)
	# System notifications talk to the desktop over D-Bus.
	find_package(Qt6 ${REFGUI_QT_MIN} REQUIRED COMPONENTS DBus)
endif()
qt_standard_project_setup(REQUIRES ${REFGUI_QT_MIN})

# QCoro::Core brings QCoro::Task. Tested with 0.13.
find_package(QCoro6 REQUIRED COMPONENTS Core Network WebSockets)
find_package(KF6SyntaxHighlighting 6.31 REQUIRED)

include(cmake/CompilerOptions.cmake)
set(REF_GUI_MERMAID_BUNDLE "" CACHE FILEPATH "Path to pele.global.js for native Mermaid rendering")
option(REF_GUI_REQUIRE_MERMAID "Fail configure if pele.global.js is not found" OFF)
add_subdirectory(third_party/md4c)
add_subdirectory(src/mermaid)
set(REF_GUI_MATH_BUNDLE "" CACHE FILEPATH "Path to mathjax-svg.global.js for native LaTeX math rendering")
option(REF_GUI_REQUIRE_MATH "Fail configure if mathjax-svg.global.js is not found" OFF)
add_subdirectory(src/math)

if(WIN32)
	include(cmake/InstallGate.cmake)
	refgui_add_install_gate()
endif()

add_subdirectory(src)

if(REF_GUI_BUILD_TESTS)
	enable_testing()
	add_subdirectory(tests)
endif()
