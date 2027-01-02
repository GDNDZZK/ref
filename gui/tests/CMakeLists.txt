# Adapted from an early version of LightBlueCube/qutie
# SPDX-License-Identifier: GPL-3.0-or-later

# One test executable `name` from `name`.cpp and SOURCES, linked to LIBS and Qt6::Test, run by ctest.
function(refgui_add_test name)
	cmake_parse_arguments(PARSE_ARGV 1 arg "" "" "SOURCES;LIBS;DEFINITIONS")
	qt_add_executable(${name} ${name}.cpp ${arg_SOURCES})
	target_link_libraries(${name} PRIVATE ${arg_LIBS} Qt6::Test)
	if(arg_DEFINITIONS)
		target_compile_definitions(${name} PRIVATE ${arg_DEFINITIONS})
	endif()
	refgui_configure_target(${name})
	if(WIN32)
		# QtTest on Windows routes output to OutputDebugString when stdout is piped under ctest;
		# log to both stdout and a per-test file so first-run failures are captured without rerunning.
		add_test(NAME ${name} COMMAND ${name} -o -,txt -o "${CMAKE_BINARY_DIR}/qt-${name}.txt,txt")
	else()
		add_test(NAME ${name} COMMAND ${name})
	endif()
endfunction()

refgui_add_test(tst_fence_splitter LIBS refgui_session)
refgui_add_test(tst_math_splitter LIBS refgui_session)

# Gui is only linked so that QAbstractItemModelTester can create the QFont and QBrush values it probes with.
refgui_add_test(tst_conversation_model SOURCES session_test_data.h LIBS refgui_session Qt6::Gui DEFINITIONS REF_FIXTURES_DIR="${PROJECT_SOURCE_DIR}/../crates/proto/fixtures")

refgui_add_test(tst_stream_commit LIBS refgui_session)
refgui_add_test(tst_stream_pacer LIBS refgui_session)

refgui_add_test(tst_proto LIBS refgui_proto DEFINITIONS REF_FIXTURES_DIR="${PROJECT_SOURCE_DIR}/../crates/proto/fixtures")

refgui_add_test(tst_server_client SOURCES coro_test.h fake_backend.h LIBS refgui_client)

refgui_add_test(tst_composer_requests SOURCES coro_test.h fake_backend.h LIBS refgui_client)

refgui_add_test(tst_composer_model SOURCES coro_test.h fake_backend.h LIBS refgui_composer)
set_tests_properties(tst_composer_model PROPERTIES ENVIRONMENT "QT_QPA_PLATFORM=offscreen") # the clipboard needs a platform

refgui_add_test(tst_plain_text DEFINITIONS REF_QML_DIR="${PROJECT_SOURCE_DIR}/src/app")

refgui_add_test(tst_backend_shutdown LIBS refgui_client)

refgui_add_test(tst_launcher SOURCES coro_test.h LIBS refgui_client)
if(WIN32)
	add_subdirectory(install_gate)
endif()

refgui_add_test(tst_conversation_feed SOURCES session_test_data.h LIBS refgui_session)

refgui_add_test(tst_session_controller SOURCES coro_test.h fake_backend.h session_test_data.h LIBS refgui_session)

refgui_add_test(tst_question_prompt LIBS refgui_session)

refgui_add_test(tst_todo_progress LIBS refgui_proto)

refgui_add_test(tst_command_line LIBS refgui_cli)

refgui_add_test(tst_icon_provider LIBS refgui_icons Qt6::Gui)
refgui_add_test(tst_mermaid LIBS refgui_mermaid Qt6::Gui Qt6::Quick)
set_tests_properties(tst_mermaid PROPERTIES ENVIRONMENT "QT_QPA_PLATFORM=offscreen")
refgui_add_test(tst_math LIBS refgui_math Qt6::Gui Qt6::Quick)
set_tests_properties(tst_math PROPERTIES ENVIRONMENT "QT_QPA_PLATFORM=offscreen")

refgui_add_test(tst_settings LIBS refgui_workspace)

refgui_add_test(tst_command_registry LIBS refgui_workspace)

refgui_add_test(tst_toast_text LIBS refgui_workspace)

refgui_add_test(tst_config_json_patcher LIBS refgui_workspace)
refgui_add_test(tst_config_editor SOURCES coro_test.h fake_backend.h LIBS refgui_workspace)
set(qml_import_paths "")
foreach(prefix IN LISTS CMAKE_PREFIX_PATH)
	list(APPEND qml_import_paths "${prefix}/lib/qml")
endforeach()
# QML_IMPORT_PATH is a path list; ';' separates the test's environment entries, hence the escape.
if(WIN32)
	list(JOIN qml_import_paths "\\;" qml_import_path)
else()
	list(JOIN qml_import_paths ":" qml_import_path)
endif()

# Tests against the real backend. Point REF_SERVER at a built ref-server
# (`cargo build -p ref-server` gives target/debug/ref-server) to enable them.
set(REF_SERVER "" CACHE FILEPATH "ref-server binary for the tests that run against it")
if(REF_SERVER)
	refgui_add_test(tst_mock_session SOURCES coro_test.h session_test_data.h LIBS refgui_session DEFINITIONS REF_SERVER_BINARY="${REF_SERVER}")

	refgui_add_test(tst_mock_composer SOURCES coro_test.h session_test_data.h LIBS refgui_composer DEFINITIONS REF_SERVER_BINARY="${REF_SERVER}")

	# The whole program, offscreen. ref-gui imports the KSyntaxHighlighting QML plugin at run
	# time, which lives in the dependency prefix.
	refgui_add_test(tst_app_smoke LIBS refgui_client DEFINITIONS
		REF_SERVER_BINARY="${REF_SERVER}"
		REF_GUI_BINARY="$<TARGET_FILE:ref-gui>"
	)
	if(WIN32)
		target_link_libraries(tst_app_smoke PRIVATE advapi32)
	endif()
	add_dependencies(tst_app_smoke ref-gui)
	set_tests_properties(tst_app_smoke PROPERTIES ENVIRONMENT "QML_IMPORT_PATH=${qml_import_path}")
endif()

foreach(name tst_prompt_draft tst_completion tst_prompt_history)
	refgui_add_test(${name} LIBS refgui_compose)
endforeach()

refgui_add_test(tst_notification_text LIBS refgui_notify)

refgui_add_test(tst_notification_center SOURCES fake_backend.h LIBS refgui_notify)

# Needs `dbus-daemon`; skips itself without it. Never touches the user's session bus.
if(UNIX AND NOT APPLE)
	refgui_add_test(tst_dbus_notifier LIBS refgui_notify)
endif()

refgui_add_test(tst_session_list SOURCES fake_backend.h LIBS refgui_workspace)

# Workspace is part of the program; the test compiles its sources.
refgui_add_test(tst_workspace SOURCES fake_backend.h
	${PROJECT_SOURCE_DIR}/src/app/workspace.cpp
	${PROJECT_SOURCE_DIR}/src/app/workspace_commands.cpp
	${PROJECT_SOURCE_DIR}/src/app/workspace_requests.cpp
	${PROJECT_SOURCE_DIR}/src/app/workspace_split.cpp
	${PROJECT_SOURCE_DIR}/src/app/workspace_update.cpp
	${PROJECT_SOURCE_DIR}/src/app/workspace.h
	${PROJECT_SOURCE_DIR}/src/app/chat_session.cpp
	${PROJECT_SOURCE_DIR}/src/app/chat_session.h
	${PROJECT_SOURCE_DIR}/src/app/tile_model.cpp
	${PROJECT_SOURCE_DIR}/src/app/tile_model.h
	${PROJECT_SOURCE_DIR}/src/app/tile_stage.cpp
	${PROJECT_SOURCE_DIR}/src/app/tile_stage.h
	${PROJECT_SOURCE_DIR}/src/app/floating_ball_helper.cpp
	${PROJECT_SOURCE_DIR}/src/app/floating_ball_helper.h
	LIBS refgui_workspace refgui_session refgui_composer refgui_cli Qt6::Gui Qt6::Qml Qt6::Quick
)
if(WIN32)
	target_link_libraries(tst_workspace PRIVATE user32)
endif()
# The translator is part of the program; the test compiles it and embeds the translations like the program does.
refgui_add_test(tst_app_translator
	SOURCES ${PROJECT_SOURCE_DIR}/src/app/app_translator.cpp ${PROJECT_SOURCE_DIR}/src/app/app_translator.h
	LIBS refgui_workspace Qt6::Gui Qt6::Qml Qt6::Quick
)
set_source_files_properties("${PROJECT_SOURCE_DIR}/src/app/Format.qml" PROPERTIES QT_RESOURCE_ALIAS "Format.qml" QT_QML_SINGLETON_TYPE TRUE)
qt_add_qml_module(tst_app_translator
	URI RefGuiFormatTest
	QML_FILES ${PROJECT_SOURCE_DIR}/src/app/Format.qml
)
set_tests_properties(tst_app_translator PROPERTIES ENVIRONMENT "QT_QPA_PLATFORM=offscreen")
qt_add_lrelease(TS_FILES ${PROJECT_SOURCE_DIR}/translations/ref-gui_zh_CN.ts ${PROJECT_SOURCE_DIR}/translations/ref-gui_en.ts
	QM_FILES_OUTPUT_VARIABLE translator_test_qm_files)
qt_add_resources(tst_app_translator translator_test_i18n PREFIX "/i18n" BASE "${CMAKE_CURRENT_BINARY_DIR}" FILES ${translator_test_qm_files})

refgui_add_test(tst_markdown_text LIBS refgui_session Qt6::Gui DEFINITIONS REF_FIXTURES_DIR="${PROJECT_SOURCE_DIR}/../crates/proto/fixtures")
set_tests_properties(tst_markdown_text PROPERTIES ENVIRONMENT "QT_QPA_PLATFORM=offscreen")

refgui_add_test(tst_tool_content LIBS refgui_session)

refgui_add_test(tst_link_colorizer
	SOURCES ${PROJECT_SOURCE_DIR}/src/app/link_colorizer.cpp ${PROJECT_SOURCE_DIR}/src/app/link_colorizer.h
	LIBS Qt6::Gui Qt6::Qml Qt6::Quick
)
target_include_directories(tst_link_colorizer PRIVATE ${PROJECT_SOURCE_DIR}/src) # links no library that brings it
set_tests_properties(tst_link_colorizer PROPERTIES ENVIRONMENT "QT_QPA_PLATFORM=offscreen")

refgui_add_test(tst_code_highlighter
	SOURCES ${PROJECT_SOURCE_DIR}/src/app/code_highlighter.cpp ${PROJECT_SOURCE_DIR}/src/app/code_highlighter.h
	LIBS KF6::SyntaxHighlighting Qt6::Gui
)
target_include_directories(tst_code_highlighter PRIVATE ${PROJECT_SOURCE_DIR}/src)
set_tests_properties(tst_code_highlighter PROPERTIES ENVIRONMENT "QT_QPA_PLATFORM=offscreen")

refgui_add_test(tst_system_fonts
	SOURCES ${PROJECT_SOURCE_DIR}/src/app/system_fonts.h
	LIBS Qt6::Gui Qt6::Qml
)
target_include_directories(tst_system_fonts PRIVATE ${PROJECT_SOURCE_DIR}/src)
set_tests_properties(tst_system_fonts PROPERTIES ENVIRONMENT "QT_QPA_PLATFORM=offscreen")

refgui_add_test(tst_floating_ball_helper
	SOURCES ${PROJECT_SOURCE_DIR}/src/app/floating_ball_helper.cpp ${PROJECT_SOURCE_DIR}/src/app/floating_ball_helper.h
	LIBS Qt6::Gui
)
target_include_directories(tst_floating_ball_helper PRIVATE ${PROJECT_SOURCE_DIR}/src)
if(WIN32)
	target_link_libraries(tst_floating_ball_helper PRIVATE user32)
endif()
set_tests_properties(tst_floating_ball_helper PROPERTIES ENVIRONMENT "QT_QPA_PLATFORM=offscreen")
# Text from the model must not reach the network. Compiles the program's network policy.
refgui_add_test(tst_network_policy
	SOURCES ${PROJECT_SOURCE_DIR}/src/app/local_only_network.cpp ${PROJECT_SOURCE_DIR}/src/app/local_only_network.h
	LIBS refgui_session Qt6::Network Qt6::Qml Qt6::Quick
	DEFINITIONS REF_QML_DIR="${PROJECT_SOURCE_DIR}/src/app"
)
set_tests_properties(tst_network_policy PROPERTIES ENVIRONMENT "QT_QPA_PLATFORM=offscreen")

set(tool_block_singletons
	Theme.qml
	Motion.qml
	Format.qml
	Links.qml
	ToolState.qml
	MessageSource.qml
	Fields.qml
	SessionTools.qml
	TodoStatus.qml
	UiScale.qml
	Activity.qml
)
set(tool_block_qml_names
	${tool_block_singletons}
	ChatView.qml
	OlderPill.qml
	NewerPill.qml
	ScrollHandle.qml
	SmoothScroller.qml
	Block.qml
	UserBlock.qml
	ImageBlock.qml
	ReasoningBlock.qml
	CompactionStreamBlock.qml
	MarkdownBlock.qml
	TableBlock.qml
	CodeBlock.qml
	MathBlock.qml
	ToolBlock.qml
	ErrorBlock.qml
	MetaBlock.qml
	ThemedScrollBar.qml
	ProseText.qml
	TableCard.qml
	CodeCard.qml
	MathCard.qml
	RichContent.qml
	StreamCaret.qml
	ImageStrip.qml
	Thumbnail.qml
	MetaText.qml
	MetaAction.qml
	CopiedFlag.qml
	IconButton.qml
	CircleButton.qml
	Lightbox.qml
	TextButton.qml
	PlainToolTip.qml
	Icon.qml
	Chevron.qml
	Pulse.qml
	Ticker.qml
	ShimmerText.qml
	Flourish.qml
	AlertBadge.qml
	TruncatedChip.qml
	ToolStateSlot.qml
	CountdownRing.qml
	ToolBody.qml
	ToolBodyBase.qml
	GenericBody.qml
	OutputSection.qml
	DiffBody.qml
	BashBody.qml
	ReadBody.qml
	GrepBody.qml
	FindBody.qml
	WebfetchBody.qml
	SessionBody.qml
	QuestionBody.qml
	TodoBody.qml
	TodoList.qml
	ModalPopup.qml
	ContextMenu.qml
	ImageActions.qml
	TodoProgress.qml
	CommandBox.qml
	QueryBox.qml
	LineView.qml
	ToolChip.qml
	ToolSection.qml
	OutputText.qml
	CopyButton.qml
	HoverCopyButton.qml
	PermissionSection.qml
	PermissionButton.qml
)
set(tool_block_qml_files "")
foreach(qml_name IN LISTS tool_block_qml_names)
	set(qml_path "${PROJECT_SOURCE_DIR}/src/app/${qml_name}")
	set_source_files_properties("${qml_path}" PROPERTIES QT_RESOURCE_ALIAS "${qml_name}")
	list(APPEND tool_block_qml_files "${qml_path}")
endforeach()
foreach(singleton_name IN LISTS tool_block_singletons)
	set_source_files_properties("${PROJECT_SOURCE_DIR}/src/app/${singleton_name}" PROPERTIES QT_QML_SINGLETON_TYPE TRUE)
endforeach()

refgui_add_test(tst_tool_block
	SOURCES session_test_data.h
		${PROJECT_SOURCE_DIR}/src/app/clipboard.h
		${PROJECT_SOURCE_DIR}/src/app/code_highlighter.cpp
		${PROJECT_SOURCE_DIR}/src/app/code_highlighter.h
		${PROJECT_SOURCE_DIR}/src/app/smooth_wheel_item.h
		${PROJECT_SOURCE_DIR}/src/app/line_view_document.cpp
		${PROJECT_SOURCE_DIR}/src/app/line_view_document.h
		${PROJECT_SOURCE_DIR}/src/app/link_colorizer.cpp
		${PROJECT_SOURCE_DIR}/src/app/link_colorizer.h
		${PROJECT_SOURCE_DIR}/src/app/markdown_document.cpp
		${PROJECT_SOURCE_DIR}/src/app/markdown_images.cpp
		${PROJECT_SOURCE_DIR}/src/app/markdown_document.h
		${PROJECT_SOURCE_DIR}/src/app/mermaid_svg_item.cpp
		${PROJECT_SOURCE_DIR}/src/app/mermaid_svg_item.h
		${PROJECT_SOURCE_DIR}/src/app/shimmer_text_item.cpp
		${PROJECT_SOURCE_DIR}/src/app/shimmer_text_item.h
		${PROJECT_SOURCE_DIR}/src/app/system_fonts.h
		${PROJECT_SOURCE_DIR}/src/app/tool_info.h
	LIBS refgui_session refgui_icons refgui_mermaid refgui_math KF6::SyntaxHighlighting Qt6::Gui Qt6::Qml Qt6::Quick Qt6::QuickControls2
)
qt_add_qml_module(tst_tool_block
	URI RefGui
	QML_FILES ${tool_block_qml_files}
)
target_include_directories(tst_tool_block PRIVATE ${PROJECT_SOURCE_DIR}/src/app)
set_tests_properties(tst_tool_block PROPERTIES ENVIRONMENT "QT_QPA_PLATFORM=offscreen;QML_IMPORT_PATH=${qml_import_path}")

add_subdirectory(prose_text)
add_subdirectory(main_window)
# A test that needs a bus starts its own, like tst_dbus_notifier.
if(UNIX AND NOT APPLE)
	get_property(refgui_tests DIRECTORY PROPERTY TESTS)
	foreach(refgui_test IN LISTS refgui_tests)
		set_property(TEST ${refgui_test} APPEND PROPERTY ENVIRONMENT_MODIFICATION
			"DBUS_SESSION_BUS_ADDRESS=set:unix:path=${CMAKE_CURRENT_BINARY_DIR}/no-session-bus")
	endforeach()
endif()
