# Copyright (C) 2026 Himanshu Chauhan
# SPDX-License-Identifier: MIT OR Apache-2.0
#
# Files on demand in Dolphin. It needs the headers of KDE Frameworks, so it is
# built apart from the rest: cmake -S dolphin -B target/dolphin
# For the older Dolphin with KDE Frameworks 5, also with -DKF=5, in a folder of
# its own.
cmake_minimum_required(VERSION 3.16)
project(gosync-dolphin LANGUAGES CXX)

set(KF 6 CACHE STRING "Version of KDE Frameworks: 5 or 6")
if(KF EQUAL 6)
    set(oldest 6.0)
elseif(KF EQUAL 5)
    # That of Ubuntu 22.04.
    set(oldest 5.92)
    set(CMAKE_CXX_STANDARD 17)
    set(CMAKE_CXX_STANDARD_REQUIRED ON)
else()
    message(FATAL_ERROR "KF has to be 5 or 6")
endif()
set(QT_MAJOR_VERSION ${KF})

find_package(ECM ${oldest} REQUIRED NO_MODULE)
list(APPEND CMAKE_MODULE_PATH ${ECM_MODULE_PATH})
include(KDEInstallDirs${KF})
include(KDECMakeSettings)
include(KDECompilerSettings NO_POLICY_SCOPE)
find_package(Qt${KF} REQUIRED COMPONENTS Core Network Widgets)
find_package(KF${KF} ${oldest} REQUIRED COMPONENTS CoreAddons KIO)

kcoreaddons_add_plugin(gosync_emblems
    SOURCES emblems.cpp INSTALL_NAMESPACE "kf${KF}/overlayicon")
target_link_libraries(gosync_emblems Qt${KF}::Network KF${KF}::KIOCore
    KF${KF}::KIOWidgets)

kcoreaddons_add_plugin(gosync_actions
    SOURCES actions.cpp INSTALL_NAMESPACE "kf${KF}/kfileitemaction")
target_link_libraries(gosync_actions Qt${KF}::Network Qt${KF}::Widgets
    KF${KF}::KIOCore KF${KF}::KIOWidgets)
