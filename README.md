# Bonewrite

**A universal rigging platform for 3D models.**

[Website](https://bonewrite.com)

Bonewrite is an ambitious rigging project focused on making high-quality skeletal rigging accessible across a wide range of 3D models, regardless of their shape, structure, or intended purpose.

The project begins with a Blender extension and is designed around a larger vision: a universal rigging engine that can eventually operate independently of Blender and support additional applications and workflows.

The goal is to move beyond traditional rigging systems that assume models are humanoid or follow a predefined anatomical structure.

## Project Vision

Traditional rigging tools frequently rely on assumptions about how a model should be structured. Those assumptions work well for conventional characters but become limiting when working with unusual creatures, non-humanoid characters, mechanical objects, or entirely custom structures.

Bonewrite aims to provide a more universal approach.

The long-term vision is a rigging system capable of working with virtually any suitable 3D mesh, allowing artists and developers to create skeletal structures and rigs without being constrained by predefined character templates.

Bonewrite is intended to serve as a foundation for a broader rigging ecosystem rather than remain limited to a single Blender add-on.

## Core Goals

- **Universal Rigging:** Design a rigging system that does not depend on humanoid anatomy or predefined character structures.
- **Mesh Flexibility:** Support a broad range of models, including conventional characters, unusual creatures, and mechanical objects.
- **Application Independence:** Keep the underlying rigging engine separate from any particular 3D application.
- **Blender Integration:** Provide an initial Blender extension that makes the engine accessible within an established 3D workflow.
- **Extensibility:** Build an architecture that can accommodate additional capabilities and application integrations over time.
- **Long-Term Independence:** Work toward a standalone application that can use the same underlying rigging technology.

## Architecture Direction

Bonewrite is intended to be developed around a separation between its core functionality and its application-specific interfaces.

### 1. Core Rigging Engine

The core engine is the foundation of the project.

It is intended to contain the underlying rigging functionality without depending on Blender-specific APIs or application interfaces.

This separation is important because the long-term objective is to make the same rigging technology available through multiple applications and potentially as a standalone product.

### 2. Blender Extension

Blender is the initial integration target.

The extension will provide the interface through which Blender users interact with Bonewrite, while relying on the underlying engine for its core functionality.

Blender-specific functionality should remain isolated from the engine wherever practical.

### 3. Future Standalone Application

The longer-term direction includes a standalone Bonewrite application.

Rather than rebuilding the rigging technology from scratch, the standalone application is intended to use the same core engine developed for the Blender integration.

This approach should allow improvements to the engine to benefit all supported interfaces.

## Development Philosophy

Bonewrite is being developed with several guiding principles:

- **Modularity:** Keep individual components independent where practical.
- **Reusability:** Avoid tying core functionality to a single application.
- **Extensibility:** Make room for future rigging techniques and additional integrations.
- **Maintainability:** Favor understandable, maintainable architecture over unnecessary complexity.
- **Long-Term Compatibility:** Design the foundation with future applications and workflows in mind.

## Project Status

<sub>Early development / Project foundation</sub>

Bonewrite is currently under development.

The project is establishing its foundation, architecture, and initial Blender integration.

The capabilities described in this README represent project goals and intended direction. They should not be interpreted as a statement that all features are currently implemented or production-ready.

## Roadmap

The following represents the general development direction. Specific milestones and implementation details may evolve as development progresses.

- [ ] Establish the foundational project architecture.
- [ ] Develop the core rigging engine.
- [ ] Establish the separation between the engine and Blender integration.
- [ ] Develop the initial Blender extension.
- [ ] Expand rigging capabilities beyond conventional humanoid structures.
- [ ] Improve support for unusual and non-standard models.
- [ ] Develop additional integration capabilities.
- [ ] Explore a standalone Bonewrite application.

## Website

For additional information about the project and its vision, visit:

**https://bonewrite.com**

## Contributing

Contribution guidelines and development documentation will be added as the project structure and development workflow are established.

## License

License information will be established as part of the project's initial repository setup.

---

**Bonewrite — Rigging without boundaries.**
