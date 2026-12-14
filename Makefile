SHELL := /bin/sh
CARGO ?= cargo

.PHONY: help check fmt fmt-check clippy test build-wasm package package-pre-publish package-list clean

help:
	@printf '%s\n' \
	  '  make check        fmt check + clippy + tests' \
	  '  make fmt          format all workspace sources' \
	  '  make fmt-check    verify formatting' \
	  '  make clippy       clippy with warnings denied' \
	  '  make test         workspace tests' \
	  '  make build-wasm   workspace build for wasm32-unknown-unknown' \
	  '  make package-list list files for all six crates' \
	  '  make package-pre-publish verify the four resolvable crates + list the two dependents' \
	  '  make package      post-publish: package + verify all six crates' \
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

package-list:
	$(CARGO) package -p ldlt-arm-core --list
	$(CARGO) package -p ldlt-arm-devs --list
	$(CARGO) package -p ldlt-arm9p --list
	$(CARGO) package -p ldlt-arm-linux --list
	$(CARGO) package -p ldlt-arm-linux-wasm --list
	$(CARGO) package -p rbrix --list

# Pre-publish CI target. ldlt-arm-linux-wasm and rbrix cannot be fully packaged
# until ldlt-arm-linux 0.1.0 is on crates.io: `cargo package` resolves their
# registry dependency and fails with "no matching package named ldlt-arm-linux".
# Their --list checks still verify the packaged file set.
package-pre-publish:
	$(CARGO) package -p ldlt-arm-core
	$(CARGO) package -p ldlt-arm-devs
	$(CARGO) package -p ldlt-arm9p
	$(CARGO) package -p ldlt-arm-linux
	$(CARGO) package -p ldlt-arm-linux-wasm --list
	$(CARGO) package -p rbrix --list

# Post-publish target: run after ldlt-arm-linux 0.1.0 is available on crates.io.
package:
	$(CARGO) package -p ldlt-arm-core
	$(CARGO) package -p ldlt-arm-devs
	$(CARGO) package -p ldlt-arm9p
	$(CARGO) package -p ldlt-arm-linux
	$(CARGO) package -p ldlt-arm-linux-wasm
	$(CARGO) package -p rbrix

clean:
	$(CARGO) clean
