# terraform-provider-meshuptime
#
#   make build          the provider binary, in bin/
#   make install        build, and print the dev_overrides block for Terraform and OpenTofu
#   make test           unit and contract tests (no server, no Terraform)
#   make testacc        acceptance tests with Terraform against a throwaway meshuptime
#   make testacc-tofu   the same with OpenTofu
#   make dev-server     run the throwaway meshuptime until Ctrl-C, for manual tries
#   make docs           regenerate docs/ from the schema, examples/ and templates/
#   make ci             check formatting, vet, run unit/contract tests and validate docs

GO             ?= go
VERSION        ?= dev
BINARY         := terraform-provider-meshuptime
ACC            := TF_ACC=1 $(GO) test ./internal/provider/ -run TestAcc -count=1 -timeout 30m

.PHONY: build install test testacc testacc-tofu dev-server docs docs-validate fmt fmt-check vet ci

build:
	$(GO) build -trimpath -ldflags "-s -w -X main.version=$(VERSION)" -o bin/$(BINARY) .

install: build
	@printf '%s\n' \
	  'Add this to ~/.terraformrc (Terraform) and/or ~/.tofurc (OpenTofu), or to a file named by' \
	  'TF_CLI_CONFIG_FILE, then skip `init` and run plan/apply directly:' \
	  '' \
	  'provider_installation {' \
	  '  dev_overrides {' \
	  '    "meshuptime/meshuptime" = "$(CURDIR)/bin"' \
	  '  }' \
	  '  direct {}' \
	  '}'

test:
	$(GO) test ./...

testacc:
	@cli=$$(command -v terraform) || { echo "terraform is required on PATH" >&2; exit 1; }; \
	  TF_ACC_TERRAFORM_PATH="$$cli" $(ACC)

testacc-tofu:
	@cli=$$(command -v tofu) || { echo "tofu is required on PATH" >&2; exit 1; }; \
	  TF_ACC_TERRAFORM_PATH="$$cli" TF_ACC_PROVIDER_NAMESPACE=meshuptime \
	    TF_ACC_PROVIDER_HOST=registry.opentofu.org $(ACC)

dev-server:
	$(GO) run ./internal/cmd/devserver

docs:
	$(GO) generate ./...

docs-validate:
	$(GO) tool tfplugindocs validate --provider-name meshuptime

# Project sources only: CI keeps its module cache in .go/ inside the provider directory.
GO_FILES = $$(find . \( -path ./.go -o -path ./.git -o -path ./bin \) -prune -o -name '*.go' -print)

fmt:
	gofmt -w $(GO_FILES)
	terraform fmt -recursive examples

fmt-check:
	@out=$$(gofmt -l $(GO_FILES)); if [ -n "$$out" ]; then echo "gofmt needed:"; echo "$$out"; exit 1; fi

vet:
	$(GO) vet ./...

ci: fmt-check vet test docs-validate
