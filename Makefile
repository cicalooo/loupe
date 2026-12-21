BIN := $(HOME)/.local/bin/loupe
APPS := $(HOME)/.local/share/applications

install:
	cargo build --release -j$$(nproc)
	install -Dm755 target/release/loupe $(BIN)
	mkdir -p $(APPS)
	sed 's|@BIN@|$(BIN)|' dist/loupe.desktop > $(APPS)/loupe.desktop
	-kbuildsycoca6 --noincremental >/dev/null 2>&1

.PHONY: install
