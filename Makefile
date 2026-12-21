BIN := $(HOME)/.local/bin/loupe
APPS := $(HOME)/.local/share/applications
UNITS := $(HOME)/.config/systemd/user

install:
	cargo build --release -j$$(nproc)
	install -Dm755 target/release/loupe $(BIN)
	mkdir -p $(APPS)
	sed 's|@BIN@|$(BIN)|' dist/loupe.desktop > $(APPS)/loupe.desktop
	-kbuildsycoca6 --noincremental >/dev/null 2>&1
	install -Dm644 dist/loupe.service $(UNITS)/loupe.service
	systemctl --user daemon-reload
	systemctl --user enable loupe.service
	# KWin authorizes by executable path: a daemon still running the replaced binary would be refused.
	systemctl --user restart loupe.service

.PHONY: install
