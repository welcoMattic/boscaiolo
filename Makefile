.PHONY: check fmt lint test build logo

## check: everything CI runs (format, lints, tests)
check: fmt lint test

fmt:
	cargo fmt --all --check

lint:
	cargo clippy --all-targets --locked -- -D warnings

test:
	cargo test --locked

build:
	cargo build --release --locked

## logo: regenerate assets/logo.{svg,png} from scripts/logo.py
logo:
	python3 scripts/logo.py
