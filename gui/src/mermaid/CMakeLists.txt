# Native Mermaid diagram rendering via QJSEngine (pele.global.js) and QtSvg.
qt_add_library(refgui_mermaid STATIC
	mermaid_image_provider.cpp
	mermaid_image_provider.h
	mermaid_renderer.cpp
	mermaid_renderer.h
	svg_preview.cpp
	svg_preview.h
)

set(_mermaid_bundle_path "")
if(REF_GUI_MERMAID_BUNDLE)
	if(NOT EXISTS "${REF_GUI_MERMAID_BUNDLE}")
		message(FATAL_ERROR "REF_GUI_MERMAID_BUNDLE does not exist: ${REF_GUI_MERMAID_BUNDLE}")
	endif()
	set(_mermaid_bundle_path "${REF_GUI_MERMAID_BUNDLE}")
elseif(EXISTS "${PROJECT_SOURCE_DIR}/../web/node_modules/pele/dist/pele.global.js")
	set(_mermaid_raw_bundle "${PROJECT_SOURCE_DIR}/../web/node_modules/pele/dist/pele.global.js")
	set(_mermaid_transpile_script "${PROJECT_SOURCE_DIR}/../web/scripts/build-gui-mermaid.mjs")
	find_program(REF_GUI_NODE_EXECUTABLE node)
	if(REF_GUI_NODE_EXECUTABLE AND EXISTS "${_mermaid_transpile_script}")
		set(_mermaid_generated_bundle "${CMAKE_CURRENT_BINARY_DIR}/pele.global.js")
		execute_process(
			COMMAND "${REF_GUI_NODE_EXECUTABLE}" "${_mermaid_transpile_script}" "${_mermaid_generated_bundle}" --input "${_mermaid_raw_bundle}"
			RESULT_VARIABLE _mermaid_transpile_result
			OUTPUT_VARIABLE _mermaid_transpile_out
			ERROR_VARIABLE _mermaid_transpile_err
		)
		if(NOT _mermaid_transpile_result EQUAL 0)
			message(FATAL_ERROR "Failed to transpile pele.global.js for QJSEngine: ${_mermaid_transpile_err} ${_mermaid_transpile_out}")
		endif()
		set_property(DIRECTORY APPEND PROPERTY CMAKE_CONFIGURE_DEPENDS "${_mermaid_raw_bundle}" "${_mermaid_transpile_script}")
		set(_mermaid_bundle_path "${_mermaid_generated_bundle}")
	elseif(REF_GUI_REQUIRE_MERMAID)
		message(FATAL_ERROR "REF_GUI_REQUIRE_MERMAID is ON, but node or build-gui-mermaid.mjs is missing to transpile pele.global.js for QJSEngine.")
	else()
		message(STATUS "ref-gui Mermaid renderer: node not found to transpile pele.global.js; falling back to highlighted source")
	endif()
endif()

if(_mermaid_bundle_path)
	get_filename_component(_mermaid_bundle_dir "${_mermaid_bundle_path}" DIRECTORY)
	set_property(DIRECTORY APPEND PROPERTY CMAKE_CONFIGURE_DEPENDS "${_mermaid_bundle_path}")
	set_source_files_properties("${_mermaid_bundle_path}" PROPERTIES QT_RESOURCE_ALIAS "pele.global.js")
	qt_add_resources(refgui_mermaid "mermaid_bundle"
		PREFIX "/mermaid"
		BASE "${_mermaid_bundle_dir}"
		FILES "${_mermaid_bundle_path}"
	)
	target_compile_definitions(refgui_mermaid PRIVATE REF_GUI_HAS_MERMAID_BUNDLE=1)
	message(STATUS "ref-gui Mermaid renderer: enabled (${_mermaid_bundle_path})")
else()
	if(REF_GUI_REQUIRE_MERMAID)
		message(FATAL_ERROR "REF_GUI_REQUIRE_MERMAID is ON, but pele.global.js was not found. Run pnpm install in web/ or set REF_GUI_MERMAID_BUNDLE.")
	endif()
	message(STATUS "ref-gui Mermaid renderer: pele.global.js not found; falling back to highlighted source")
endif()
target_include_directories(refgui_mermaid PUBLIC ${PROJECT_SOURCE_DIR}/src)
target_link_libraries(refgui_mermaid
	PUBLIC
		Qt6::Core
		Qt6::Gui
		Qt6::Qml
		Qt6::Quick
	PRIVATE
		Qt6::Svg
)
refgui_configure_target(refgui_mermaid)
