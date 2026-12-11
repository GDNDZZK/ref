set(prose_text_singletons
	Theme.qml
	Links.qml
	UiScale.qml
)
set(prose_text_qml_names
	${prose_text_singletons}
	PlainToolTip.qml
	ProseText.qml
)
set(prose_text_qml_files "")
foreach(qml_name IN LISTS prose_text_qml_names)
	set(qml_path "${PROJECT_SOURCE_DIR}/src/app/${qml_name}")
	set_source_files_properties("${qml_path}" PROPERTIES QT_RESOURCE_ALIAS "${qml_name}")
	list(APPEND prose_text_qml_files "${qml_path}")
endforeach()
foreach(singleton_name IN LISTS prose_text_singletons)
	set_source_files_properties("${PROJECT_SOURCE_DIR}/src/app/${singleton_name}" PROPERTIES QT_QML_SINGLETON_TYPE TRUE)
endforeach()

refgui_add_test(tst_prose_text
	SOURCES
		${PROJECT_SOURCE_DIR}/src/app/cjk_emphasis_cleaner.cpp
		${PROJECT_SOURCE_DIR}/src/app/cjk_emphasis_cleaner.h
		${PROJECT_SOURCE_DIR}/src/app/clipboard.h
		${PROJECT_SOURCE_DIR}/src/app/inline_math_decorator.cpp
		${PROJECT_SOURCE_DIR}/src/app/inline_math_decorator.h
		${PROJECT_SOURCE_DIR}/src/app/link_colorizer.cpp
		${PROJECT_SOURCE_DIR}/src/app/link_colorizer.h
		${PROJECT_SOURCE_DIR}/src/app/system_fonts.h
	LIBS refgui_session refgui_math Qt6::Gui Qt6::Qml Qt6::Quick Qt6::QuickControls2
)
qt_add_qml_module(tst_prose_text
	URI RefGui
	QML_FILES ${prose_text_qml_files}
)
target_include_directories(tst_prose_text PRIVATE ${PROJECT_SOURCE_DIR}/src/app)
set_tests_properties(tst_prose_text PROPERTIES ENVIRONMENT "QT_QPA_PLATFORM=offscreen;QML_IMPORT_PATH=${qml_import_path}")
if(UNIX AND NOT APPLE)
	set_property(TEST tst_prose_text APPEND PROPERTY ENVIRONMENT_MODIFICATION
		"DBUS_SESSION_BUS_ADDRESS=set:unix:path=${CMAKE_BINARY_DIR}/tests/no-session-bus")
endif()
