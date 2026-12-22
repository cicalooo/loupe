# Per-user install by default. Packagers: make PREFIX=/usr DESTDIR="$pkgdir" files
PREFIX ?= $(HOME)/.local
BIN := $(PREFIX)/bin/loupe
APPS := $(PREFIX)/share/applications
UNITS := $(if $(filter $(HOME)/.local,$(PREFIX)),$(HOME)/.config/systemd/user,$(PREFIX)/lib/systemd/user)

install: build files
	-kbuildsycoca6 --noincremental >/dev/null 2>&1
	systemctl --user daemon-reload
	systemctl --user enable loupe.service
	# KWin authorizes by executable path: a daemon still running the replaced binary would be refused.
	systemctl --user restart loupe.service

build:
	cargo build --release -j$$(nproc)

# KWin grants ScreenShot2 only to the exe named in the desktop file, so both name the final $(BIN).
files:
	install -Dm755 target/release/loupe $(DESTDIR)$(BIN)
	mkdir -p $(DESTDIR)$(APPS) $(DESTDIR)$(UNITS)
	sed 's|@BIN@|$(BIN)|' dist/loupe.desktop > $(DESTDIR)$(APPS)/loupe.desktop
	sed 's|@BIN@|$(BIN)|' dist/loupe.service > $(DESTDIR)$(UNITS)/loupe.service

# Full-screen capture time, installed loupe vs Spectacle: make bench RUNS=10
bench:
	dist/bench.sh $(or $(RUNS),5)

.PHONY: install build files bench
