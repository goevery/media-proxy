---
name: terraform-provider-docs
description: Use when configuration or reference documentation for a public Terraform Registry provider is needed.
---

1. Read the provider address from the `source` attribute in `required_providers`.
2. Look up the selected provider version in `.terraform.lock.hcl`.
3. Discover its repository URL from `.data.attributes.source` at:

   ```text
   https://registry.terraform.io/v2/providers/<namespace>/<provider>
   ```

4. Call the Skill tool with `dependency-docs`, providing the repository URL and resolved version.
