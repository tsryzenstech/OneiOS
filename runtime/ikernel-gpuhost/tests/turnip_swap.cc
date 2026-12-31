// SPDX-License-Identifier: MIT
// Draw known colours into B8G8R8A8 and R8G8B8A8 images with the phone's own Turnip, once in system memory and once in tile
// memory, and read the bytes back. Red and blue have to come out the same in both modes: Turnip picks one per pass, by load.
// The third mode loads and stores tile memory by draws, the way of a surface whose size is not whole tiles.
// Run on the phone: turnip_swap /data/local/tmp/oneios/runtime/lib/libvulkan_freedreno.so (docs/port-handoff/turnip-swap.md)
#define VK_NO_PROTOTYPES
#include <vulkan/vulkan.h>

#include <dlfcn.h>
#include <sys/mman.h>
#include <sys/wait.h>
#include <unistd.h>

#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <vector>

static const uint32_t kVert[] =
#include "turnip_swap.vert.inc"
   ;
static const uint32_t kDraw[] =
#include "turnip_swap_draw.frag.inc"
   ;
static const uint32_t kRead[] =
#include "turnip_swap_read.frag.inc"
   ;

#define FNS(X)                                                                                                                   \
   X(EnumeratePhysicalDevices) X(GetPhysicalDeviceProperties) X(GetPhysicalDeviceMemoryProperties) X(CreateDevice)               \
   X(EnumerateDeviceExtensionProperties) X(GetDeviceQueue) X(CreateImage) X(GetImageMemoryRequirements) X(AllocateMemory)       \
   X(BindImageMemory) X(MapMemory) X(CreateImageView) X(CreateRenderPass) X(CreateFramebuffer) X(CreateShaderModule)             \
   X(CreatePipelineLayout) X(CreateGraphicsPipelines) X(CreateCommandPool) X(AllocateCommandBuffers) X(BeginCommandBuffer)      \
   X(EndCommandBuffer) X(CmdBeginRenderPass) X(CmdEndRenderPass) X(CmdNextSubpass) X(CmdBindPipeline) X(CmdSetScissor)           \
   X(CmdSetViewport) X(CmdPushConstants) X(CmdDraw) X(CmdPipelineBarrier) X(CmdCopyImageToBuffer) X(CreateBuffer)                \
   X(GetBufferMemoryRequirements) X(BindBufferMemory) X(QueueSubmit) X(QueueWaitIdle) X(GetImageSubresourceLayout)               \
   X(CreateDescriptorSetLayout) X(CreateDescriptorPool) X(AllocateDescriptorSets) X(UpdateDescriptorSets)                        \
   X(CmdBindDescriptorSets) X(DestroyImage) X(FreeMemory) X(DestroyBuffer)
#define X(n) static PFN_vk##n n;
FNS(X)
#undef X

#define CHECK(e)                                                                                                                 \
   do {                                                                                                                          \
      VkResult r_ = (e);                                                                                                         \
      if (r_ != VK_SUCCESS) {                                                                                                    \
         printf("%s:%d: %s = %d\n", __FILE__, __LINE__, #e, r_);                                                                 \
         exit(2);                                                                                                                \
      }                                                                                                                          \
   } while (0)

static VkDevice dev;
static VkQueue queue;
static VkPhysicalDeviceMemoryProperties mem_props;
static bool has_host_import;

static uint32_t
memory_type(uint32_t bits, VkMemoryPropertyFlags want)
{
   for (uint32_t i = 0; i < mem_props.memoryTypeCount; i++)
      if ((bits & (1u << i)) && (mem_props.memoryTypes[i].propertyFlags & want) == want)
         return i;
   printf("no memory type for %#x\n", bits);
   exit(2);
}

enum Where { LINEAR, LINEAR_IMPORT, OPTIMAL };
enum Work { CLEAR, DRAW, LOAD, READ_OWN };

struct Case {
   Where where;
   bool mutable_format;
   VkFormat format;
   uint32_t w, h;
   Work work;
};

static const char *kWhere[] = {"linear", "linear-import", "optimal"};
static const char *kWork[] = {"clear", "draw", "load", "read-own"};

// The picture: the left half is drawn (r, g, b) = (0.2, 0.4, 0.8), the right half is the clear or the loaded (0.8, 0.4, 0.2).
// READ_OWN then adds 0.2 to green by reading the attachment in a second subpass.
static bool
run(const Case &c, VkCommandPool pool)
{
   const VkFormat unorm = c.format == VK_FORMAT_B8G8R8A8_SRGB ? VK_FORMAT_B8G8R8A8_UNORM : c.format;
   const VkFormat srgb = unorm == VK_FORMAT_B8G8R8A8_UNORM ? VK_FORMAT_B8G8R8A8_SRGB : VK_FORMAT_R8G8B8A8_SRGB;
   const VkFormat formats[] = {unorm, srgb};
   VkImageFormatListCreateInfo list{VK_STRUCTURE_TYPE_IMAGE_FORMAT_LIST_CREATE_INFO, nullptr, 2, formats};
   VkExternalMemoryImageCreateInfo ext{VK_STRUCTURE_TYPE_EXTERNAL_MEMORY_IMAGE_CREATE_INFO, nullptr,
                                       VK_EXTERNAL_MEMORY_HANDLE_TYPE_HOST_ALLOCATION_BIT_EXT};
   VkImageCreateInfo ici{VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO};
   if (c.mutable_format) {
      ici.flags = VK_IMAGE_CREATE_MUTABLE_FORMAT_BIT;
      ici.pNext = &list;
   }
   if (c.where == LINEAR_IMPORT) {
      ext.pNext = ici.pNext;
      ici.pNext = &ext;
   }
   ici.imageType = VK_IMAGE_TYPE_2D;
   ici.format = c.format;
   ici.extent = {c.w, c.h, 1};
   ici.mipLevels = ici.arrayLayers = 1;
   ici.samples = VK_SAMPLE_COUNT_1_BIT;
   ici.tiling = c.where == OPTIMAL ? VK_IMAGE_TILING_OPTIMAL : VK_IMAGE_TILING_LINEAR;
   ici.usage = VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | VK_IMAGE_USAGE_SAMPLED_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT;
   if (c.work == READ_OWN)
      ici.usage |= VK_IMAGE_USAGE_INPUT_ATTACHMENT_BIT;
   ici.initialLayout = c.where == OPTIMAL ? VK_IMAGE_LAYOUT_UNDEFINED : VK_IMAGE_LAYOUT_PREINITIALIZED;
   VkImage image;
   CHECK(CreateImage(dev, &ici, nullptr, &image));
   VkMemoryRequirements req;
   GetImageMemoryRequirements(dev, image, &req);
   const VkMemoryPropertyFlags host = VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT;
   VkMemoryAllocateInfo mai{VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO, nullptr, (req.size + 4095) & ~4095ull,
                            memory_type(req.memoryTypeBits, c.where == OPTIMAL ? 0 : host)};
   VkImportMemoryHostPointerInfoEXT import{VK_STRUCTURE_TYPE_IMPORT_MEMORY_HOST_POINTER_INFO_EXT, nullptr,
                                           VK_EXTERNAL_MEMORY_HANDLE_TYPE_HOST_ALLOCATION_BIT_EXT};
   void *own = nullptr;
   if (c.where == LINEAR_IMPORT) {
      own = mmap(nullptr, mai.allocationSize, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_POPULATE, -1, 0);
      import.pHostPointer = own;
      mai.pNext = &import;
   }
   VkDeviceMemory memory;
   CHECK(AllocateMemory(dev, &mai, nullptr, &memory));
   CHECK(BindImageMemory(dev, image, memory, 0));

   uint8_t *texels = nullptr;
   size_t pitch = c.w * 4;
   const bool bgra = unorm == VK_FORMAT_B8G8R8A8_UNORM;
   if (c.where != OPTIMAL) {
      VkImageSubresource sub{VK_IMAGE_ASPECT_COLOR_BIT, 0, 0};
      VkSubresourceLayout layout;
      GetImageSubresourceLayout(dev, image, &sub, &layout);
      pitch = layout.rowPitch;
      void *map = own;
      if (!own)
         CHECK(MapMemory(dev, memory, 0, VK_WHOLE_SIZE, 0, &map));
      texels = static_cast<uint8_t *>(map) + layout.offset;
      const uint8_t before[4] = {uint8_t(bgra ? 51 : 204), 102, uint8_t(bgra ? 204 : 51), 255};
      for (uint32_t y = 0; y < c.h; y++)
         for (uint32_t x = 0; x < c.w; x++)
            memcpy(texels + y * pitch + x * 4, before, 4);
   }

   VkAttachmentDescription att{};
   att.format = unorm;
   att.samples = VK_SAMPLE_COUNT_1_BIT;
   att.loadOp = c.work == LOAD ? VK_ATTACHMENT_LOAD_OP_LOAD : VK_ATTACHMENT_LOAD_OP_CLEAR;
   att.storeOp = VK_ATTACHMENT_STORE_OP_STORE;
   att.initialLayout = c.work == LOAD ? VK_IMAGE_LAYOUT_GENERAL : VK_IMAGE_LAYOUT_UNDEFINED;
   att.finalLayout = VK_IMAGE_LAYOUT_GENERAL;
   VkAttachmentReference ref{0, VK_IMAGE_LAYOUT_GENERAL};
   VkSubpassDescription subs[2]{};
   subs[0].colorAttachmentCount = subs[1].colorAttachmentCount = 1;
   subs[0].pColorAttachments = subs[1].pColorAttachments = &ref;
   subs[1].inputAttachmentCount = 1;
   subs[1].pInputAttachments = &ref;
   VkSubpassDependency dep{0, 1, VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT, VK_PIPELINE_STAGE_FRAGMENT_SHADER_BIT,
                           VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT, VK_ACCESS_INPUT_ATTACHMENT_READ_BIT,
                           VK_DEPENDENCY_BY_REGION_BIT};
   const bool reads = c.work == READ_OWN;
   VkRenderPassCreateInfo rpci{VK_STRUCTURE_TYPE_RENDER_PASS_CREATE_INFO};
   rpci.attachmentCount = 1;
   rpci.pAttachments = &att;
   rpci.subpassCount = reads ? 2 : 1;
   rpci.pSubpasses = subs;
   rpci.dependencyCount = reads ? 1 : 0;
   rpci.pDependencies = &dep;
   VkRenderPass pass;
   CHECK(CreateRenderPass(dev, &rpci, nullptr, &pass));
   VkImageViewCreateInfo vci{VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO};
   vci.image = image;
   vci.viewType = VK_IMAGE_VIEW_TYPE_2D;
   vci.format = unorm;
   vci.subresourceRange = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1};
   VkImageView view;
   CHECK(CreateImageView(dev, &vci, nullptr, &view));
   VkFramebufferCreateInfo fci{VK_STRUCTURE_TYPE_FRAMEBUFFER_CREATE_INFO, nullptr, 0, pass, 1, &view, c.w, c.h, 1};
   VkFramebuffer fb;
   CHECK(CreateFramebuffer(dev, &fci, nullptr, &fb));

   VkDescriptorSetLayoutBinding bind{0, VK_DESCRIPTOR_TYPE_INPUT_ATTACHMENT, 1, VK_SHADER_STAGE_FRAGMENT_BIT, nullptr};
   VkDescriptorSetLayoutCreateInfo dlci{VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO, nullptr, 0, 1, &bind};
   VkDescriptorSetLayout dsl;
   CHECK(CreateDescriptorSetLayout(dev, &dlci, nullptr, &dsl));
   VkDescriptorPoolSize size{VK_DESCRIPTOR_TYPE_INPUT_ATTACHMENT, 1};
   VkDescriptorPoolCreateInfo dpci{VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO, nullptr, 0, 1, 1, &size};
   VkDescriptorPool dpool;
   CHECK(CreateDescriptorPool(dev, &dpci, nullptr, &dpool));
   VkDescriptorSetAllocateInfo dsai{VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO, nullptr, dpool, 1, &dsl};
   VkDescriptorSet set;
   CHECK(AllocateDescriptorSets(dev, &dsai, &set));
   if (reads) {
      VkDescriptorImageInfo info{VK_NULL_HANDLE, view, VK_IMAGE_LAYOUT_GENERAL};
      VkWriteDescriptorSet write{VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET, nullptr, set, 0, 0, 1,
                                 VK_DESCRIPTOR_TYPE_INPUT_ATTACHMENT, &info, nullptr, nullptr};
      UpdateDescriptorSets(dev, 1, &write, 0, nullptr);
   }
   VkPushConstantRange range{VK_SHADER_STAGE_FRAGMENT_BIT, 0, 16};
   VkPipelineLayoutCreateInfo plci{VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO, nullptr, 0, 1, &dsl, 1, &range};
   VkPipelineLayout layout;
   CHECK(CreatePipelineLayout(dev, &plci, nullptr, &layout));

   auto module = [](const uint32_t *code, size_t bytes) {
      VkShaderModuleCreateInfo smci{VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO, nullptr, 0, bytes, code};
      VkShaderModule m;
      CHECK(CreateShaderModule(dev, &smci, nullptr, &m));
      return m;
   };
   auto pipeline = [&](VkShaderModule frag, uint32_t subpass) {
      VkPipelineShaderStageCreateInfo stages[2]{};
      stages[0] = {VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, nullptr, 0, VK_SHADER_STAGE_VERTEX_BIT,
                   module(kVert, sizeof(kVert)), "main", nullptr};
      stages[1] = {VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, nullptr, 0, VK_SHADER_STAGE_FRAGMENT_BIT, frag, "main",
                   nullptr};
      VkPipelineVertexInputStateCreateInfo vi{VK_STRUCTURE_TYPE_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO};
      VkPipelineInputAssemblyStateCreateInfo ia{VK_STRUCTURE_TYPE_PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO, nullptr, 0,
                                                VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST, VK_FALSE};
      VkPipelineViewportStateCreateInfo vp{VK_STRUCTURE_TYPE_PIPELINE_VIEWPORT_STATE_CREATE_INFO, nullptr, 0, 1, nullptr, 1,
                                           nullptr};
      VkPipelineRasterizationStateCreateInfo rs{VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO};
      rs.lineWidth = 1;
      VkPipelineMultisampleStateCreateInfo ms{VK_STRUCTURE_TYPE_PIPELINE_MULTISAMPLE_STATE_CREATE_INFO};
      ms.rasterizationSamples = VK_SAMPLE_COUNT_1_BIT;
      VkPipelineColorBlendAttachmentState blend{};
      blend.colorWriteMask = 0xf;
      VkPipelineColorBlendStateCreateInfo cb{VK_STRUCTURE_TYPE_PIPELINE_COLOR_BLEND_STATE_CREATE_INFO};
      cb.attachmentCount = 1;
      cb.pAttachments = &blend;
      const VkDynamicState states[] = {VK_DYNAMIC_STATE_VIEWPORT, VK_DYNAMIC_STATE_SCISSOR};
      VkPipelineDynamicStateCreateInfo dy{VK_STRUCTURE_TYPE_PIPELINE_DYNAMIC_STATE_CREATE_INFO, nullptr, 0, 2, states};
      VkGraphicsPipelineCreateInfo gp{VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO};
      gp.stageCount = 2;
      gp.pStages = stages;
      gp.pVertexInputState = &vi;
      gp.pInputAssemblyState = &ia;
      gp.pViewportState = &vp;
      gp.pRasterizationState = &rs;
      gp.pMultisampleState = &ms;
      gp.pColorBlendState = &cb;
      gp.pDynamicState = &dy;
      gp.layout = layout;
      gp.renderPass = pass;
      gp.subpass = subpass;
      VkPipeline p;
      CHECK(CreateGraphicsPipelines(dev, VK_NULL_HANDLE, 1, &gp, nullptr, &p));
      return p;
   };
   VkPipeline draw = pipeline(module(kDraw, sizeof(kDraw)), 0);
   VkPipeline read = reads ? pipeline(module(kRead, sizeof(kRead)), 1) : VK_NULL_HANDLE;

   VkBuffer buffer = VK_NULL_HANDLE;
   VkDeviceMemory buffer_memory = VK_NULL_HANDLE;
   if (c.where == OPTIMAL) {
      VkBufferCreateInfo bci{VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO, nullptr, 0, pitch * c.h, VK_BUFFER_USAGE_TRANSFER_DST_BIT};
      CHECK(CreateBuffer(dev, &bci, nullptr, &buffer));
      VkMemoryRequirements br;
      GetBufferMemoryRequirements(dev, buffer, &br);
      VkMemoryAllocateInfo bmai{VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO, nullptr, br.size, memory_type(br.memoryTypeBits, host)};
      CHECK(AllocateMemory(dev, &bmai, nullptr, &buffer_memory));
      CHECK(BindBufferMemory(dev, buffer, buffer_memory, 0));
      void *map;
      CHECK(MapMemory(dev, buffer_memory, 0, VK_WHOLE_SIZE, 0, &map));
      texels = static_cast<uint8_t *>(map);
   }

   VkCommandBufferAllocateInfo cbai{VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO, nullptr, pool,
                                    VK_COMMAND_BUFFER_LEVEL_PRIMARY, 1};
   VkCommandBuffer cmd;
   CHECK(AllocateCommandBuffers(dev, &cbai, &cmd));
   VkCommandBufferBeginInfo cbbi{VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO};
   CHECK(BeginCommandBuffer(cmd, &cbbi));
   VkImageMemoryBarrier ib{VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER};
   ib.srcAccessMask = VK_ACCESS_HOST_WRITE_BIT;
   ib.dstAccessMask = VK_ACCESS_MEMORY_READ_BIT | VK_ACCESS_MEMORY_WRITE_BIT;
   ib.oldLayout = ici.initialLayout;
   ib.newLayout = VK_IMAGE_LAYOUT_GENERAL;
   ib.srcQueueFamilyIndex = ib.dstQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED;
   ib.image = image;
   ib.subresourceRange = vci.subresourceRange;
   CmdPipelineBarrier(cmd, VK_PIPELINE_STAGE_HOST_BIT, VK_PIPELINE_STAGE_ALL_COMMANDS_BIT, 0, 0, nullptr, 0, nullptr, 1, &ib);
   VkClearValue clear{};
   clear.color = {{0.8f, 0.4f, 0.2f, 1.0f}};
   VkRenderPassBeginInfo rbi{VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO, nullptr, pass, fb, {{0, 0}, {c.w, c.h}}, 1, &clear};
   CmdBeginRenderPass(cmd, &rbi, VK_SUBPASS_CONTENTS_INLINE);
   VkViewport viewport{0, 0, float(c.w), float(c.h), 0, 1};
   VkRect2D left{{0, 0}, {c.w / 2, c.h}}, all{{0, 0}, {c.w, c.h}};
   if (c.work != CLEAR) {
      const float color[4] = {0.2f, 0.4f, 0.8f, 1.0f};
      CmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, draw);
      CmdSetViewport(cmd, 0, 1, &viewport);
      CmdSetScissor(cmd, 0, 1, &left);
      CmdPushConstants(cmd, layout, VK_SHADER_STAGE_FRAGMENT_BIT, 0, 16, color);
      CmdDraw(cmd, 3, 1, 0, 0);
   }
   if (reads) {
      CmdNextSubpass(cmd, VK_SUBPASS_CONTENTS_INLINE);
      CmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, read);
      CmdSetScissor(cmd, 0, 1, &all);
      CmdBindDescriptorSets(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, layout, 0, 1, &set, 0, nullptr);
      CmdDraw(cmd, 3, 1, 0, 0);
   }
   CmdEndRenderPass(cmd);
   VkMemoryBarrier mb{VK_STRUCTURE_TYPE_MEMORY_BARRIER, nullptr, VK_ACCESS_MEMORY_WRITE_BIT,
                      VK_ACCESS_MEMORY_READ_BIT | VK_ACCESS_HOST_READ_BIT};
   CmdPipelineBarrier(cmd, VK_PIPELINE_STAGE_ALL_COMMANDS_BIT, VK_PIPELINE_STAGE_ALL_COMMANDS_BIT | VK_PIPELINE_STAGE_HOST_BIT, 0,
                      1, &mb, 0, nullptr, 0, nullptr);
   if (c.where == OPTIMAL) {
      VkBufferImageCopy copy{0, 0, 0, {VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1}, {0, 0, 0}, {c.w, c.h, 1}};
      CmdCopyImageToBuffer(cmd, image, VK_IMAGE_LAYOUT_GENERAL, buffer, 1, &copy);
      CmdPipelineBarrier(cmd, VK_PIPELINE_STAGE_ALL_COMMANDS_BIT, VK_PIPELINE_STAGE_HOST_BIT, 0, 1, &mb, 0, nullptr, 0, nullptr);
   }
   CHECK(EndCommandBuffer(cmd));
   VkSubmitInfo si{VK_STRUCTURE_TYPE_SUBMIT_INFO, nullptr, 0, nullptr, nullptr, 1, &cmd, 0, nullptr};
   CHECK(QueueSubmit(queue, 1, &si, VK_NULL_HANDLE));
   CHECK(QueueWaitIdle(queue));

   // Every texel, so that the uneven last row of tiles and each tile's edge count too.
   const uint8_t green = reads ? 153 : 102;
   uint64_t wrong[2]{}, exchanged[2]{};
   uint8_t first[2][4]{};
   for (uint32_t y = 0; y < c.h; y++) {
      for (uint32_t x = 0; x < c.w; x++) {
         const int right = c.work == CLEAR || x >= c.w / 2;
         const uint8_t *t = texels + y * pitch + x * 4;
         const uint8_t r = t[bgra ? 2 : 0], b = t[bgra ? 0 : 2];
         const uint8_t want_r = right ? 204 : 51, want_b = right ? 51 : 204;
         auto near = [](uint8_t a, uint8_t w) { return abs(int(a) - int(w)) <= 2; };
         if (near(r, want_r) && near(b, want_b) && near(t[1], green))
            continue;
         if (!wrong[right]++) {
            const uint8_t got[4] = {r, t[1], b, t[3]};
            memcpy(first[right], got, 4);
         }
         exchanged[right] += near(b, want_r) && near(r, want_b) && near(t[1], green);
      }
   }
   const bool ok = !wrong[0] && !wrong[1];
   printf("%-4s %-13s %-9s %s %4ux%-4u %-8s", ok ? "ok" : "FAIL", kWhere[c.where], c.mutable_format ? "mutable" : "fixed",
          bgra ? "bgra8" : "rgba8", c.w, c.h, kWork[c.work]);
   for (int side = 0; side < 2; side++)
      if (wrong[side])
         printf(" | %s: %llu texels wrong, %llu of them red/blue exchanged, first (%u, %u, %u)", side ? "background" : "drawn",
                (unsigned long long)wrong[side], (unsigned long long)exchanged[side], first[side][0], first[side][1],
                first[side][2]);
   printf("\n");
   DestroyImage(dev, image, nullptr);
   FreeMemory(dev, memory, nullptr);
   if (own)
      munmap(own, mai.allocationSize);
   if (buffer) {
      DestroyBuffer(dev, buffer, nullptr);
      FreeMemory(dev, buffer_memory, nullptr);
   }
   return ok;
}

// Android's Turnip is a HAL module: its one export is HMI, whose open() gives the instance entries (hardware/hwvulkan.h).
struct HalModule;
struct HalDevice {
   uint32_t tag, version;
   HalModule *module;
   uint64_t reserved[12];
   int (*close)(HalDevice *);
   PFN_vkEnumerateInstanceExtensionProperties extensions;
   PFN_vkCreateInstance create;
   PFN_vkGetInstanceProcAddr gipa;
};
struct HalMethods {
   int (*open)(const HalModule *, const char *, HalDevice **);
};
struct HalModule {
   uint32_t tag;
   uint16_t module_api, hal_api;
   const char *id, *name, *author;
   HalMethods *methods;
};

static int
child(const char *driver)
{
   void *lib = dlopen(driver, RTLD_NOW | RTLD_LOCAL);
   if (!lib) {
      printf("%s\n", dlerror());
      return 2;
   }
   PFN_vkGetInstanceProcAddr gipa;
   PFN_vkCreateInstance create;
   if (auto *hal = static_cast<HalModule *>(dlsym(lib, "HMI"))) {
      HalDevice *device = nullptr;
      if (hal->methods->open(hal, "vk0", &device) || !device) {
         printf("%s does not open\n", driver);
         return 2;
      }
      gipa = device->gipa;
      create = device->create;
   } else {
      gipa = reinterpret_cast<PFN_vkGetInstanceProcAddr>(dlsym(lib, "vk_icdGetInstanceProcAddr"));
      if (!gipa) {
         printf("%s has no Vulkan entry\n", driver);
         return 2;
      }
      create = reinterpret_cast<PFN_vkCreateInstance>(gipa(nullptr, "vkCreateInstance"));
   }
   VkApplicationInfo app{VK_STRUCTURE_TYPE_APPLICATION_INFO};
   app.apiVersion = VK_API_VERSION_1_3;
   VkInstanceCreateInfo ici{VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO, nullptr, 0, &app};
   VkInstance instance;
   CHECK(create(&ici, nullptr, &instance));
#define X(n) n = reinterpret_cast<PFN_vk##n>(gipa(instance, "vk" #n));
   FNS(X)
#undef X
   uint32_t count = 1;
   VkPhysicalDevice phys;
   EnumeratePhysicalDevices(instance, &count, &phys);
   VkPhysicalDeviceProperties props;
   GetPhysicalDeviceProperties(phys, &props);
   GetPhysicalDeviceMemoryProperties(phys, &mem_props);
   uint32_t n = 0;
   EnumerateDeviceExtensionProperties(phys, nullptr, &n, nullptr);
   std::vector<VkExtensionProperties> exts(n);
   EnumerateDeviceExtensionProperties(phys, nullptr, &n, exts.data());
   for (const auto &e : exts)
      has_host_import |= !strcmp(e.extensionName, VK_EXT_EXTERNAL_MEMORY_HOST_EXTENSION_NAME);
   const char *names[] = {VK_EXT_EXTERNAL_MEMORY_HOST_EXTENSION_NAME};
   const float priority = 0.0f;
   VkDeviceQueueCreateInfo qci{VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO, nullptr, 0, 0, 1, &priority};
   VkDeviceCreateInfo dci{VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO};
   dci.queueCreateInfoCount = 1;
   dci.pQueueCreateInfos = &qci;
   dci.enabledExtensionCount = has_host_import ? 1 : 0;
   dci.ppEnabledExtensionNames = names;
   CHECK(CreateDevice(phys, &dci, nullptr, &dev));
   GetDeviceQueue(dev, 0, 0, &queue);
   VkCommandPoolCreateInfo cpci{VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO};
   VkCommandPool pool;
   CHECK(CreateCommandPool(dev, &cpci, nullptr, &pool));
   printf("== %s, TU_DEBUG=%s, host import %s\n", props.deviceName, getenv("TU_DEBUG"), has_host_import ? "yes" : "no");

   int failed = 0;
   for (Where where : {LINEAR, LINEAR_IMPORT, OPTIMAL}) {
      if (where == LINEAR_IMPORT && !has_host_import)
         continue;
      for (bool mutable_format : {false, true})
         for (VkFormat format : {VK_FORMAT_B8G8R8A8_UNORM, VK_FORMAT_R8G8B8A8_UNORM})
            for (uint32_t h : {3120u, 3104u}) // 3120 is not whole 32-line blocks, 3104 is
               for (Work work : {CLEAR, DRAW, LOAD, READ_OWN}) {
                  if (where == OPTIMAL && work == LOAD)
                     continue;
                  failed += !run({where, mutable_format, format, 1440, h, work}, pool);
                  fflush(stdout);
               }
   }
   printf("== %d failed\n", failed);
   return failed ? 1 : 0;
}

int
main(int argc, char **argv)
{
   if (argc < 2) {
      fprintf(stderr, "usage: %s DRIVER.so [sysmem | gmem | gmem,3d_load,unaligned_store]\n", argv[0]);
      return 2;
   }
   int worst = 0;
   for (const char *mode : {"sysmem", "gmem", "gmem,3d_load,unaligned_store"}) {
      if (argc > 2 && strcmp(argv[2], mode))
         continue;
      // Turnip reads TU_DEBUG once per process.
      fflush(stdout);
      pid_t pid = fork();
      if (!pid) {
         char debug[64];
         snprintf(debug, sizeof(debug), "nocb,%s", mode);
         setenv("TU_DEBUG", debug, 1);
         int r = child(argv[1]);
         fflush(stdout);
         _exit(r);
      }
      int status = 0;
      waitpid(pid, &status, 0);
      int code = WIFEXITED(status) ? WEXITSTATUS(status) : 128 + WTERMSIG(status);
      if (code > worst)
         worst = code;
   }
   return worst;
}
