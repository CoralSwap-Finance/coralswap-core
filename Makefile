.PHONY: build build-optimized release-build release-container benchmark size-check test-scripts test coverage lint fmt clean deploy-testnet

# Build all contracts (debug profile)
build:
	soroban contract build

# Build all contracts with release profile, optimised for WASM deployment.
# Produces .wasm files in target/wasm32v1-none/release/ ready for
# on-chain upload.
build-optimized:
	cargo build --release --target wasm32v1-none

release-build:
	bash scripts/build-release.sh

release-container:
	bash scripts/build-release-container.sh

benchmark:
	bash scripts/benchmark.sh

size-check:
	bash scripts/check-size.sh

test-scripts:
	bash scripts/test-scripts.sh

# Run the full workspace test suite
test:
	cargo test

# Run the test suite under cargo-llvm-cov and enforce the per-member
# coverage floors recorded in coverage.toml (requires cargo-llvm-cov).
coverage:
	./scripts/check-coverage.sh

# Run Clippy with zero-warning policy
lint:
	cargo clippy --all-targets -- -D warnings

# Format all source files
fmt:
	cargo fmt --all

# Remove build artefacts
clean:
	cargo clean

# Deploy all contracts to Soroban testnet.
# Requires the deployer identity to be configured with stellar keys.
# Usage: make deploy NETWORK=testnet IDENTITY=deployer
# For mainnet: make deploy NETWORK=mainnet IDENTITY=deployer
deploy:
	@if [ -z "$(IDENTITY)" ]; then \
		echo "Error: IDENTITY is required. Usage: make deploy NETWORK=testnet IDENTITY=deployer"; \
		exit 1; \
	fi
	@if [ "$(NETWORK)" = "mainnet" ]; then \
		echo "Error: Deploying to mainnet requires --confirm-mainnet flag"; \
		echo "Usage: ./scripts/deploy.sh --network mainnet --identity <identity> --confirm-mainnet"; \
		exit 1; \
	fi
	./scripts/deploy.sh --network $(NETWORK) --identity $(IDENTITY)

deploy-mainnet:
	@if [ -z "$(IDENTITY)" ]; then \
		echo "Error: IDENTITY is required. Usage: make deploy-mainnet IDENTITY=deployer"; \
		exit 1; \
	fi
	./scripts/deploy.sh --network mainnet --identity $(IDENTITY) --confirm-mainnet
