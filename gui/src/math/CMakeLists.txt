# Native LaTeX math formula rendering via QJSEngine (mathjax-svg.global.js) and QtSvg.
qt_add_library(refgui_math STATIC
	math_image_provider.cpp
	math_image_provider.h
	math_renderer.cpp
	math_renderer.h
)

set(_math_bundle_path "")
if(REF_GUI_MATH_BUNDLE)
	if(NOT EXISTS "${REF_GUI_MATH_BUNDLE}")
		message(FATAL_ERROR "REF_GUI_MATH_BUNDLE does not exist: ${REF_GUI_MATH_BUNDLE}")
	endif()
	set(_math_bundle_path "${REF_GUI_MATH_BUNDLE}")
elseif(EXISTS "${PROJECT_SOURCE_DIR}/../web/node_modules/mathjax-full/js/mathjax.js")
	set(_math_pkg_marker "${PROJECT_SOURCE_DIR}/../web/node_modules/mathjax-full/package.json")
	set(_math_build_script "${PROJECT_SOURCE_DIR}/../web/scripts/build-gui-math.mjs")
	find_program(REF_GUI_NODE_EXECUTABLE node)
	if(REF_GUI_NODE_EXECUTABLE AND EXISTS "${_math_build_script}")
		set(_math_generated_bundle "${CMAKE_CURRENT_BINARY_DIR}/mathjax-svg.global.js")
		execute_process(
			COMMAND "${REF_GUI_NODE_EXECUTABLE}" "${_math_build_script}" "${_math_generated_bundle}"
			RESULT_VARIABLE _math_build_result
			OUTPUT_VARIABLE _math_build_out
			ERROR_VARIABLE _math_build_err
		)
		if(NOT _math_build_result EQUAL 0)
			message(FATAL_ERROR "Failed to build mathjax-svg.global.js for QJSEngine: ${_math_build_err} ${_math_build_out}")
		endif()
		set_property(DIRECTORY APPEND PROPERTY CMAKE_CONFIGURE_DEPENDS "${_math_pkg_marker}" "${_math_build_script}")
		set(_math_bundle_path "${_math_generated_bundle}")
	elseif(REF_GUI_REQUIRE_MATH)
		message(FATAL_ERROR "REF_GUI_REQUIRE_MATH is ON, but node or build-gui-math.mjs is missing to build mathjax-svg.global.js for QJSEngine.")
	else()
		message(STATUS "ref-gui Math renderer: node not found to build mathjax-svg.global.js; falling back to LaTeX source")
	endif()
endif()

if(_math_bundle_path)
	get_filename_component(_math_bundle_dir "${_math_bundle_path}" DIRECTORY)
	set_property(DIRECTORY APPEND PROPERTY CMAKE_CONFIGURE_DEPENDS "${_math_bundle_path}")
	set_source_files_properties("${_math_bundle_path}" PROPERTIES QT_RESOURCE_ALIAS "mathjax-svg.global.js")
	qt_add_resources(refgui_math "math_bundle"
		PREFIX "/math"
		BASE "${_math_bundle_dir}"
		FILES "${_math_bundle_path}"
	)
	target_compile_definitions(refgui_math PRIVATE REF_GUI_HAS_MATH_BUNDLE=1)
	message(STATUS "ref-gui Math renderer: enabled (${_math_bundle_path})")
else()
	if(REF_GUI_REQUIRE_MATH)
		message(FATAL_ERROR "REF_GUI_REQUIRE_MATH is ON, but mathjax-full was not found. Run pnpm install in web/ or set REF_GUI_MATH_BUNDLE.")
	endif()
	message(STATUS "ref-gui Math renderer: mathjax-full not found; falling back to LaTeX source")
endif()

target_include_directories(refgui_math PUBLIC ${PROJECT_SOURCE_DIR}/src)
target_link_libraries(refgui_math
	PUBLIC
		Qt6::Core
		Qt6::Gui
		Qt6::Qml
		Qt6::Quick
	PRIVATE
		Qt6::Svg
)
refgui_configure_target(refgui_math)
