.PHONY: check fmt clippy doc test perf dogfood audit lint ci file-sizes test-layout

check: fmt clippy test dogfood

lint: fmt clippy doc file-sizes test-layout audit

ci: fmt clippy doc file-sizes test-layout test perf dogfood audit

fmt:
	cargo fmt --check

clippy:
	cargo clippy --locked --all-targets -- -D warnings

doc:
	RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --locked

test:
	cargo test --locked

perf:
	cargo test --locked --release -- --ignored

dogfood:
	cargo run --locked -- check --strict

audit:
	cargo audit --deny warnings
	cargo deny check
	cargo machete

file-sizes:
	@oversized=$$(find src -type f -name '*.rs' \
		-exec sh -c 'for f do lines=$$(wc -l < "$$f" | tr -d " "); if [ "$$lines" -gt 700 ]; then printf "%6d %s\n" "$$lines" "$$f"; fi; done' _ {} + | sort -rn); \
	if [ -n "$$oversized" ]; then \
		echo "Production .rs files in src/ exceeding 700 lines:"; \
		printf '%s\n' "$$oversized"; \
		exit 1; \
	else \
		echo "OK: all src/**/*.rs files are <= 700 lines"; \
	fi

test-layout:
	@fail=0; \
	bad_files=$$(find src -type f \( -name 'tests.rs' -o -name '*_test.rs' -o -name '*_tests.rs' -o -path '*/tests/*' \)); \
	if [ -n "$$bad_files" ]; then \
		echo "Unit test files must live under tests/unit/, not src/:"; \
		printf '%s\n' "$$bad_files"; \
		fail=1; \
	fi; \
	inline_mods=$$(grep -rnE '^[[:space:]]*(pub(\([^)]*\))?[[:space:]]+)?mod[[:space:]]+tests[[:space:]]*[{]' src/ || true); \
	if [ -n "$$inline_mods" ]; then \
		echo "Inline 'mod tests {' blocks are disallowed in src/ (mirror under tests/unit/):"; \
		printf '%s\n' "$$inline_mods"; \
		fail=1; \
	fi; \
	inline_tests=$$(grep -rnE '^[[:space:]]*#\[([a-zA-Z0-9_]+::)?test\]' src/ || true); \
	if [ -n "$$inline_tests" ]; then \
		echo "Inline '#[test]' attributes are disallowed in src/ (mirror under tests/unit/):"; \
		printf '%s\n' "$$inline_tests"; \
		fail=1; \
	fi; \
	if [ ! -d tests/unit ]; then \
		echo "Missing tests/unit/ directory"; \
		exit 1; \
	fi; \
	unit_files=$$(find tests/unit -type f -name '*.rs' | sort); \
	if [ -z "$$unit_files" ]; then \
		echo "No unit test files found under tests/unit/"; \
		exit 1; \
	fi; \
	printf '%s\n' "$$unit_files" | { \
		subfail=0; \
		while IFS= read -r tf; do \
			[ -n "$$tf" ] || continue; \
			rel=$${tf#tests/unit/}; \
			sf="src/$$rel"; \
			rel_re=$$(printf '%s' "$$rel" | sed 's/[.[\\*^$$()+?{|]/\\&/g'); \
			if [ ! -f "$$sf" ]; then \
				echo "Missing mirrored source file for $$tf (expected $$sf)"; \
				subfail=1; \
			elif ! grep -Eq '^[[:space:]]*#\[path[[:space:]]*=[[:space:]]*"(\.\./)+tests/unit/'"$$rel_re"'"]' "$$sf"; then \
				echo "Unwired unit test file $$tf (missing #[path = \"...tests/unit/$$rel\"] in $$sf)"; \
				subfail=1; \
			fi; \
		done; \
		exit "$$subfail"; \
	} || fail=1; \
	src_files=$$(find src -type f -name '*.rs' | sort); \
	printf '%s\n' "$$src_files" | { \
		subfail=0; \
		while IFS= read -r sf; do \
			[ -n "$$sf" ] || continue; \
			case "$$sf" in src/lib.rs|src/main.rs) continue ;; esac; \
			rel=$${sf#src/}; \
			tf="tests/unit/$$rel"; \
			if [ ! -f "$$tf" ]; then \
				echo "Missing mirrored unit test file for $$sf (expected $$tf)"; \
				subfail=1; \
			fi; \
		done; \
		exit "$$subfail"; \
	} || fail=1; \
	if [ "$$fail" -ne 0 ]; then \
		exit 1; \
	else \
		echo "OK: tests/unit/ mirrors src/ 1-to-1 and all unit test files are wired"; \
	fi
