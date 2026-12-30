# Copyright (C) 2026 Himanshu Chauhan
# SPDX-License-Identifier: MIT OR Apache-2.0
#
# Files on demand in Dolphin. It needs the headers of KDE Frameworks 6, so it is
# built apart from the rest: cmake -S dolphin -B target/dolphin
cmake_minimum_required(VERSION 3.16)
project(gosync-dolphin LANGUAGES CXX)

find_package(ECM 6.0 REQUIRED NO_MODULE)
list(APPEND CMAKE_MODULE_PATH ${ECM_MODULE_PATH})
include(KDEInstallDirs)
include(KDECMakeSettings)
include(KDECompilerSettings NO_POLICY_SCOPE)
find_package(Qt6 REQUIRED COMPONENTS Core Network Widgets)
find_package(KF6 6.0 REQUIRED COMPONENTS CoreAddons KIO)

kcoreaddons_add_plugin(gosync_emblems
    SOURCES emblems.cpp INSTALL_NAMESPACE "kf6/overlayicon")
target_link_libraries(gosync_emblems Qt6::Network KF6::KIOCore)

kcoreaddons_add_plugin(gosync_actions
    SOURCES actions.cpp INSTALL_NAMESPACE "kf6/kfileitemaction")
target_link_libraries(gosync_actions Qt6::Network Qt6::Widgets
    KF6::KIOCore KF6::KIOWidgets)
