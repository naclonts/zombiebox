# Zombiebox developer shortcuts. Run `make` with no target to list them.
SHELL := /bin/bash
.DEFAULT_GOAL := help

ZOMBIEBOX_DEBUG_LOADOUT ?= 1
export ZOMBIEBOX_DEBUG_LOADOUT

MOBILE_DIR := apps/mobile
GRADLE_APK := $(MOBILE_DIR)/android/app/build/outputs/apk/release/app-release.apk
APK := $(MOBILE_DIR)/build/zombiebox-android.apk

.PHONY: help apk build install run

help:
	@echo 'make apk      Build the sideloadable release APK -> $(APK)'
	@echo 'make build    Alias for `make apk`'
	@echo 'make install  Install $(APK) on a USB device with `adb install -r`'
	@echo 'make run      Run the browser playtest (cargo run --release --locked -p zombiebox-web)'

apk:
	@bash scripts/build-android.sh
	mkdir -p $(MOBILE_DIR)/build
	cp $(GRADLE_APK) $(APK)
	@sha256sum $(APK)

build: apk

install:
	@test -f $(APK) || $(MAKE) apk
	adb install -r $(APK)

run:
	cargo run --release --locked -p zombiebox-web
