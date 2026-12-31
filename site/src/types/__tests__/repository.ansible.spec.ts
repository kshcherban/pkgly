// ABOUTME: Verifies Ansible repository metadata is registered in the admin UI types.
// ABOUTME: Checks both repository creation and configuration component maps.
import { configTypes, repositoryTypes } from "@/types/repository";

describe("Ansible repository metadata", () => {
  it("includes ansible in repositoryTypes and configTypes", () => {
    const repo = repositoryTypes.find((type) => type.name === "ansible");
    expect(repo).toBeDefined();
    expect(repo?.properName).toMatch(/ansible/i);
    const config = configTypes.find((type) => type.name === "ansible");
    expect(config).toBeDefined();
    expect(config?.title).toMatch(/Ansible/);
  });
});
