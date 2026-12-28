# What the window keeps above single sessions: settings, commands, the session lists.
qt_add_library(refgui_workspace STATIC
	backend_config.cpp
	backend_config.h
	command_registry.cpp
	command_registry.h
	config_json_patcher.cpp
	config_json_patcher.h
	config_editor_controller.cpp
	config_editor_controller.h
	config_editor_resets.cpp
	connection.cpp
	connection.h
	session_directory.cpp
	session_directory.h
	session_list_model.cpp
	session_list_model.h
	settings.cpp
	settings.h
	state_paths.cpp
	state_paths.h
	stash_controller.cpp
	stash_controller.h
	toast_text.cpp
	toast_text.h
)

target_include_directories(refgui_workspace PUBLIC ${PROJECT_SOURCE_DIR}/src)
target_link_libraries(refgui_workspace PUBLIC Qt6::Core refgui_proto refgui_client)
refgui_configure_target(refgui_workspace)
