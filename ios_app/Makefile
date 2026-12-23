# Builds Secret and installs it on your iPhone and Mac.
#
#   make            both
#   make iphone     only the iPhone, over the network or by cable, whichever is there
#   make mac        only this Mac, into /Applications
#   make testflight upload the iPhone app to TestFlight, to install it from anywhere
#
# With more than one iPhone, name one:  make iphone DEVICE="Name or UDID"

PROJECT  := secret.xcodeproj
SCHEME   := secret
CONFIG   ?= Release
BUILD    := build
APP      := $(SCHEME).app
BUNDLE   := com.umangsurana.secret
APPS     ?= /Applications
DEVICE   ?=

XCODEBUILD = xcodebuild -project $(PROJECT) -scheme $(SCHEME) -configuration $(CONFIG) \
	-allowProvisioningUpdates -quiet COMPILER_INDEX_STORE_ENABLE=NO

IOS_APP := $(BUILD)/ios/Build/Products/$(CONFIG)-iphoneos/$(APP)
ARCHIVE := $(BUILD)/testflight/Secret.xcarchive
MAC_APP := $(BUILD)/mac/Build/Products/$(CONFIG)/$(APP)

# Real iPhones, one on each line: its pairing state, its UDID ("-" until it trusts this Mac), and how it is reached.
# After it was set up once with a cable, the network is enough.
FIND_IPHONES = xcrun devicectl list devices --json-output - 2>/dev/null | /usr/bin/jq -r '.result.devices[].properties \
	| select(.hardware.productFamily == "iPhone" and .hardware.fidelity != "simulated") \
	| "\(.connection.pairingState // "unknown") \(.hardware.udid // "-") \(.connection.transportType // "none")"'

.PHONY: all install iphone mac build build-iphone build-mac archive testflight devices clean help

all: install

install: mac iphone

build: build-mac build-iphone

build-mac:
	$(XCODEBUILD) -destination 'generic/platform=macOS' -derivedDataPath $(BUILD)/mac build

build-iphone:
	$(XCODEBUILD) -destination 'generic/platform=iOS' -derivedDataPath $(BUILD)/ios build

mac: build-mac
	@osascript -e 'if application id "$(BUNDLE)" is running then tell application id "$(BUNDLE)" to quit' >/dev/null 2>&1 || true
	@if [ -e "$(APPS)/Secret.app" ] && [ "$$(defaults read "$(APPS)/Secret.app/Contents/Info" CFBundleIdentifier 2>/dev/null)" != "$(BUNDLE)" ]; then \
		echo "$(APPS)/Secret.app is a different app. Move it away first, or choose a folder with APPS=…"; exit 1; \
	fi
	@rm -rf "$(APPS)/Secret.app"
	ditto "$(MAC_APP)" "$(APPS)/Secret.app"
	open "$(APPS)/Secret.app"
	@echo "Installed on this Mac: $(APPS)/Secret.app"

# Building for the phone itself also registers it with your developer account, if it is new.
iphone:
	@device="$(DEVICE)"; \
	if [ -z "$$device" ]; then \
		all=$$($(FIND_IPHONES)); \
		found=$$(echo "$$all" | awk '$$1 == "paired" && $$2 != "-" {print $$2}'); \
		if [ -z "$$all" ]; then \
			echo "No iPhone found. Connect it with a cable that carries data, and unlock it."; exit 1; \
		fi; \
		if [ -z "$$found" ]; then \
			echo "An iPhone is connected, but this Mac cannot use it for development yet."; \
			echo "1. Unlock this Mac: while its screen is locked, macOS ignores newly connected phones."; \
			echo "2. Unlock the iPhone, unplug it, and plug it in again."; \
			echo "3. If the iPhone asks, tap Trust and enter its passcode. Then run this again."; exit 1; \
		fi; \
		if [ $$(echo "$$found" | wc -l) -gt 1 ]; then \
			echo "More than one iPhone. Choose one with DEVICE=…"; $(MAKE) --no-print-directory devices; exit 1; \
		fi; \
		device="$$found"; \
		case "$$all" in \
			*"$$device localNetwork"*) echo "Installing over the network. Keep the iPhone unlocked.";; \
			*"$$device wired"*) echo "Installing over the cable.";; \
			*) echo "The iPhone is paired, but was not seen just now. Trying anyway: unlock it, on the same Wi-Fi as this Mac or with a cable.";; \
		esac; \
	fi; \
	case "$$device" in *[!0-9A-Fa-f-]*) destination="platform=iOS,name=$$device";; *) destination="platform=iOS,id=$$device";; esac; \
	set -e; \
	$(XCODEBUILD) -allowProvisioningDeviceRegistration -destination-timeout 60 -destination "$$destination" -derivedDataPath $(BUILD)/ios build; \
	xcrun devicectl device install app --device "$$device" "$(IOS_APP)"; \
	xcrun devicectl device process launch --terminate-existing --device "$$device" $(BUNDLE) \
		|| echo "Installed, but it could not be opened. Is the iPhone unlocked?"

archive:
	@rm -rf "$(ARCHIVE)"
	$(XCODEBUILD) -destination 'generic/platform=iOS' -derivedDataPath $(BUILD)/ios -archivePath "$(ARCHIVE)" archive

# For internal testers only. Xcode's developer account signs and uploads it, and picks the next build number.
testflight: archive
	xcodebuild -exportArchive -archivePath "$(ARCHIVE)" -exportOptionsPlist Config/TestFlight.plist \
		-exportPath $(BUILD)/testflight/export -allowProvisioningUpdates
	@echo "Uploaded. It appears in TestFlight once Apple has processed it."

devices:
	@xcrun devicectl list devices

clean:
	rm -rf $(BUILD)

help:
	@sed -n 's/^# \{0,1\}//p' Makefile | head -8
