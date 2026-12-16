# Shortcuts for the usual commands; the work is cargo's (and `cargo xtask`'s),
# so they behave the same with or without make.
#
#   make / make build  debug build (no run)
#   make release       release build (no run)
#   make run           debug build and run
#   make run-release   release build and run
#   make install       release build, installed and set up as a session
#   make uninstall     back to the system's own shell
#   make dist          an installer in target/dist (Windows MSI, Linux .run,
#                      FreeBSD .pkg)
#   make check         format check, clippy, tests

CARGO ?= cargo

.PHONY: build release run run-release install uninstall dist check

build:
	$(CARGO) build

release:
	$(CARGO) build --release

run:
	$(CARGO) run

run-release:
	$(CARGO) run --release

install:
	$(CARGO) xtask install

uninstall:
	$(CARGO) xtask uninstall

dist:
	$(CARGO) xtask dist

check:
	$(CARGO) fmt --all -- --check
	$(CARGO) clippy --workspace --all-targets
	$(CARGO) test --workspace
