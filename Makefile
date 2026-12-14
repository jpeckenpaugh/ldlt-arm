SHELL := /bin/sh
CARGO ?= cargo

.PHONY: help check fmt fmt-check clippy test build-wasm linux-upload-check package package-list clean

help:
	@printf '%s\n' \
	  '  make check        fmt check + clippy + tests' \
	  '  make fmt          format all workspace sources' \
	  '  make fmt-check    verify formatting' \
	  '  make clippy       clippy with warnings denied' \
	  '  make test         workspace tests' \
	  '  make build-wasm   workspace build for wasm32-unknown-unknown' \
	  '  make linux-upload-check  build wasm + headless upload gate (KERNEL=6.19)' \
	  '  make package-list list files for all six crates' \
	  '  make package      package + verify all six crates' \
	  '  make clean        remove build artifacts'

check: fmt-check clippy test

fmt:
	$(CARGO) fmt --all

fmt-check:
	$(CARGO) fmt --all --check

clippy:
	$(CARGO) clippy --workspace --all-targets -- -D warnings

test:
	$(CARGO) test --workspace

build-wasm:
	$(CARGO) build --workspace --target wasm32-unknown-unknown

KERNEL ?= 6.19
linux-upload-check:
	sh web/linux/build.sh
	node scripts/linux-upload-check.mjs --kernel $(KERNEL)

package-list:
	$(CARGO) package -p ldlt-arm-core --list
	$(CARGO) package -p ldlt-arm-devs --list
	$(CARGO) package -p ldlt-arm9p --list
	$(CARGO) package -p ldlt-arm-linux --list
	$(CARGO) package -p ldlt-arm-linux-wasm --list
	$(CARGO) package -p rbrix --list

package:
	$(CARGO) package -p ldlt-arm-core
	$(CARGO) package -p ldlt-arm-devs
	$(CARGO) package -p ldlt-arm9p
	$(CARGO) package -p ldlt-arm-linux
	# Host package verification cannot link a no_std wasm cdylib; the wasm
	# build is the authoritative check for this crate.
	$(CARGO) package -p ldlt-arm-linux-wasm --no-verify
	$(CARGO) package -p rbrix

clean:
	$(CARGO) clean
