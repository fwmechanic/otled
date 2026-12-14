# Makefile for the `otl` Rust CLI

CARGO ?= cargo
BIN    ?= otl
OTLDIR ?= $(HOME)/SKPLUS

# Set RELEASE=0 for debug builds
RELEASE ?= 1

ifeq ($(RELEASE),1)
  BUILD_MODE = --release
  TARGET_DIR = target/release
else
  BUILD_MODE =
  TARGET_DIR = target/debug
endif

.PHONY: help build run test fmt clippy clean install check canon json watch diff history binpath skpdoc openpdf

help:
	@echo "Common targets:"
	@echo "  build        Build ($(if $(RELEASE),release,debug))"
	@echo "  run ARGS=..  Run with args (e.g., ARGS='--canon file.OTL')"
	@echo "  test         Run tests"
	@echo "  fmt          Format code (rustfmt)"
	@echo "  clippy       Lint with clippy (deny warnings)"
	@echo "  clean        Clean target directory"
	@echo "  install      cargo install --path ."
	@echo "  check        fmt + clippy + test"
	@echo "  canon FILE=  Print canonical dump for FILE"
	@echo "  json FILE=   Print JSON for FILE"
	@echo "  watch [OTLDIR=..] [ARGS=..]  Watch dir with tools/watch-otl.sh (default: ~/SKPLUS)"
	@echo "  diff PREV= CURR=             What differs between two versions of an outline"
	@echo "  history FILE= [FIND=text]    The saves of FILE, from the versions otled kept"
	@echo "  binpath      Print built binary path"
	@echo "  skpdoc       Build PDF for about_skplus/cmds_key_mappings.md and open"
	@echo "  %.pdf        Generic: build PDF from Markdown via pandoc"
	@echo "  roundtrip    Round-trip all .OTL under ~/SKPLUS (read-only src)"

# -------- Pandoc PDF (Markdown -> PDF) --------
PANDOC ?= pandoc
PDF_ENGINE ?= pdflatex
# Markdown reader flavor (source now controls breaks via formatting)
PANDOC_FROM ?= markdown
PANDOC_FLAGS ?= --toc --toc-depth=2 -V geometry:margin=1in

# Generic rule: any foo.pdf from foo.md
%.pdf: %.md
	@echo $(PANDOC) -f $(PANDOC_FROM) $< -o $@ --pdf-engine=$(PDF_ENGINE) $(PANDOC_FLAGS)
	@$(PANDOC) -f $(PANDOC_FROM) "$<" -o "$@" --pdf-engine="$(PDF_ENGINE)" $(PANDOC_FLAGS)

# Specific helper for Sidekick Plus command doc

skpdoc:
	@$(MAKE) about_skplus/cmds_key_mappings.pdf
	@command -v xdg-open >/dev/null 2>&1 && xdg-open about_skplus/cmds_key_mappings.pdf >/dev/null 2>&1 || true

openpdf:
	@command -v xdg-open >/dev/null 2>&1 && xdg-open "$(FILE)" >/dev/null 2>&1 || echo "Use: make openpdf FILE=path/to/file.pdf"

build:
	$(CARGO) build $(BUILD_MODE)

run:
	$(CARGO) run $(BUILD_MODE) -- $(ARGS)

test:
	$(CARGO) test

fmt:
	$(CARGO) fmt --all

clippy:
	$(CARGO) clippy --all-targets -- -D warnings

clean:
	$(CARGO) clean

install:
	$(CARGO) install --path .

check: fmt clippy test

canon:
	@test -n "$(FILE)" || (echo "Usage: make canon FILE=path/to/file.OTL" && exit 2)
	$(CARGO) run $(BUILD_MODE) -- --canon "$(FILE)"

json:
	@test -n "$(FILE)" || (echo "Usage: make json FILE=path/to/file.OTL" && exit 2)
	$(CARGO) run $(BUILD_MODE) -- --json "$(FILE)"

watch:
	@test -n "$(OTLDIR)" || (echo "Usage: make watch OTLDIR=<file|dir> [ARGS='--validate']" && exit 2)
	@echo "Watching: $(OTLDIR)"
	./tools/watch-otl.sh "$(OTLDIR)" -- $(ARGS)

diff:
	@test -n "$(PREV)" -a -n "$(CURR)" || (echo "Usage: make diff PREV=prev.OTL CURR=curr.OTL" && exit 2)
	$(CARGO) run $(BUILD_MODE) -- --diff "$(PREV)" "$(CURR)"

history:
	@test -n "$(FILE)" || (echo "Usage: make history FILE=path/to/file.OTL [FIND=text]" && exit 2)
	$(CARGO) run $(BUILD_MODE) -- --history "$(FILE)" $(if $(FIND),--find '$(FIND)',)

binpath:
	@echo $(TARGET_DIR)/$(BIN)

# Round-trip real files under a source directory (read-only), defaulting to ~/SKPLUS
.PHONY: roundtrip
roundtrip:
	@echo "Round-tripping .OTL files under $${OTL_SRC_RO_DIR:-$$HOME/SKPLUS} ..."
	OTL_SRC_RO_DIR=$${OTL_SRC_RO_DIR:-$$HOME/SKPLUS} $(CARGO) test roundtrip_real_dir -- --ignored --nocapture
