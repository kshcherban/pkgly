import { mount } from "@vue/test-utils";
import { describe, expect, it } from "vitest";
import { defineComponent, h, markRaw, nextTick, reactive } from "vue";
import ReleaseAgeSettings from "../ReleaseAgeSettings.vue";
import type { ProxyReleaseAgeConfig } from "@/types/repository";

const TextInputStub = defineComponent({
  props: ["modelValue", "id"],
  emits: ["update:modelValue"],
  setup(props, { emit }) {
    // Mirrors the bound value as text, like Vuetify does when the field loses focus.
    return () =>
      h("div", [
        h("input", {
          id: props.id,
          value: props.modelValue,
          onInput: (event: Event) => emit("update:modelValue", (event.target as HTMLInputElement).value),
        }),
        h("span", { class: `shown-${props.id}` }, props.modelValue),
      ]);
  },
});

function mountWith(config: ProxyReleaseAgeConfig) {
  const model = reactive(config);
  const wrapper = mount(ReleaseAgeSettings, {
    props: { modelValue: model },
    global: { stubs: { TextInput: TextInputStub } },
  });
  return { wrapper, model };
}

describe("ReleaseAgeSettings", () => {
  it("defaults to a disabled policy", () => {
    const { wrapper } = mountWith({});
    expect((wrapper.find("#minimum-release-age-hours").element as HTMLInputElement).value).toBe("0");
  });

  it("stores whole, non-negative hours", async () => {
    const { wrapper, model } = mountWith({ minimum_release_age_hours: 0 });
    const input = wrapper.find("#minimum-release-age-hours");
    await input.setValue("72");
    expect(model.minimum_release_age_hours).toBe(72);
    await input.setValue("-1");
    await input.setValue("1.5");
    expect(model.minimum_release_age_hours).toBe(72);
    await input.setValue("");
    expect(model.minimum_release_age_hours).toBe(0);
  });

  it("parses comma separated exclusions", async () => {
    const { wrapper, model } = mountWith({ release_age_exclusions: [] });
    await wrapper.find("#release-age-exclusions").setValue(" @my-org/* , Contoso.Internal,, ");
    expect(model.release_age_exclusions).toEqual(["@my-org/*", "Contoso.Internal"]);
  });

  it("keeps entered values when the parent config is not reactive", async () => {
    // Configs loaded from the API are plain objects; edits must still stick.
    const config = markRaw({ type: "Proxy", routes: [] } as ProxyReleaseAgeConfig);
    const wrapper = mount(ReleaseAgeSettings, {
      props: { modelValue: config },
      global: { stubs: { TextInput: TextInputStub } },
    });
    await wrapper.find("#minimum-release-age-hours").setValue("72");
    await wrapper.find("#release-age-exclusions").setValue("@my-org/*,");
    await nextTick();
    expect(wrapper.find(".shown-minimum-release-age-hours").text()).toBe("72");
    expect(wrapper.find(".shown-release-age-exclusions").text()).toBe("@my-org/*,");
    expect(config.minimum_release_age_hours).toBe(72);
    expect(config.release_age_exclusions).toEqual(["@my-org/*"]);
  });

  it("resyncs when the parent replaces the config", async () => {
    const wrapper = mount(ReleaseAgeSettings, {
      props: { modelValue: { minimum_release_age_hours: 0 } },
      global: { stubs: { TextInput: TextInputStub } },
    });
    await wrapper.setProps({ modelValue: { minimum_release_age_hours: 24, release_age_exclusions: ["a"] } });
    expect(wrapper.find(".shown-minimum-release-age-hours").text()).toBe("24");
    expect(wrapper.find(".shown-release-age-exclusions").text()).toBe("a");
  });
});
