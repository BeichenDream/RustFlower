# Java Web 路由查询

在 CLI 中用 `routes` 列出声明，用 `match-url` 或 `url` 匹配具体请求。
MCP 对应 `list_routes` 和 `match_url`。查询只读取工作空间的 flat 索引，不会向输入 URL 发请求。
索引在添加或重新打开工作空间时根据输入重建。

```text
routes --framework spring --app-only
routes --kind interceptor
routes --framework spring-boot --kind filter
routes --framework spring-boot --kind servlet
routes --kind security_chain
routes --kind security_filter
routes --kind registration
routes --kind proxy
url /api/books/42 --method GET
match-url https://example.org/shop/api/books/42 --context-path /shop --jar 0
```

MCP 的 `list_routes` 接收路径片段、框架、种类、方法和范围等可选参数。

```json
{"path":"books","method":"GET","scope":{"jar":0,"limit":20}}
```

`match_url` 接收具体路径或 HTTP(S) URL。可以指定应用 ID、上下文路径和分派类型。
省略方法时分别保留不同 HTTP 方法的候选项。主机名、查询参数和片段不参与路径匹配。

```json
{"url":"https://example.org/shop/api/books/42","method":"GET","jar":0,"context_path":"/shop","dispatcher":"REQUEST"}
```

## 支持范围

以下清单按 `framework` 的值排列。每项列出已经实现的常用声明形式。对于 Spring、Javalin、Spark 等分组 API，索引会把常量前缀与同一类中可解析的回调路径拼接起来。

| 框架参数 | 可识别的声明 |
|---|---|
| `spring` | MVC 和 WebFlux 的 RequestMapping 系列、同一输入中常见的自定义组合注解、明确标为 Controller 的 HttpExchange 方法、RouterFunctions 和 RequestPredicates 的常量路径、常见 MVC XML 映射、MVC 的 HandlerInterceptor 注册 |
| `servlet` | javax 和 jakarta 的 WebServlet、WebFilter，web.xml、web-fragment.xml，ServletContext 注册后调用 addMapping、addMappingForUrlPatterns 和 addMappingForServletNames |
| `spring-boot` | 筛选 `servlet` 中的 FilterRegistrationBean、ServletRegistrationBean 以及 Spring 自动注册的 Filter |
| `spring-security` | Servlet 应用的 SecurityFilterChain Bean、securityMatcher、方法上的 @Order 和显式添加的过滤器 |
| `jaxrs` | javax 和 jakarta 的 Path、HTTP 动词、同输入的 HttpMethod 自定义动词、单一 ApplicationPath。适用于 Jersey、RESTEasy 等使用这些注解的实现 |
| `struts2`、`struts1` | Struts XML、Namespace、Action、Actions、struts-config.xml。匹配具体 URL 时支持常见的 .action 后缀 |
| `micronaut`、`quarkus` | Micronaut Controller 和方法注解，Quarkus Reactive Routes 的 RouteBase、Route、重复声明 |
| `armeria`、`jooby` | PathPrefix、Path 和 HTTP 方法注解，常见的直接注册调用 |
| `solon`、`nutz`、`jfinal` | Mapping 和动词注解、At、Path 和公开 void action、ActionKey、NotAction |
| `vaadin`、`websocket` | Route、RouteAlias 视图和 javax、jakarta 的 ServerEndpoint |
| `play` | conf/routes 和 .routes 文件中的静态动词、路径及方法声明 |
| `javalin`、`spark`、`vertx` | 直接注册常量路径、Vert.x Router 和 Route 的常见链式 handler 调用 |
| `helidon`、`undertow`、`ratpack` | HttpRules、RoutingHandler、PathHandler、Chain 等常见路由方法 |
| `httpserver` | JDK HttpServer 和 HttpsServer 的 createContext 常量前缀 |
| `cxf`、`jaxws` | Spring XML 中 CXF JAX-WS endpoint、server 与 sun-jaxws.xml 的 endpoint |
| `gateway`、`zuul` | application、bootstrap、gateway 及其环境变体的 YAML 和 properties 中的 Gateway Path、Method 谓词及 Zuul path |

## Spring Security 的 SecurityFilterChain

在 CLI 中先用 `routes --kind security_chain` 查看链的选择条件，再用 `routes --kind security_filter` 查看显式注册的过滤器。可传入路径片段、`--class` 或 `--jar` 缩小范围。用 `url /books/new --method GET` 查看这次请求会选中的链。

MCP 的 `list_routes` 使用以下参数。将 `kind` 换成 `security_filter` 可以查看各条链内的显式注册。

```json
{"framework":"spring-security","kind":"security_chain"}
```

向 `match_url` 传入具体请求。带有 HTTP 方法限制的匹配器会区分 GET、POST 等方法。

```json
{"url":"/shop/books/new","context_path":"/shop","method":"GET"}
```

### 链的选择

- `matcher_patterns` 记录 `securityMatcher` 的路径。一次传入多个路径时任意命中即可。连续调用时最后一次覆盖前面的值。未声明选择条件的标准 `HttpSecurity` 构建方法默认匹配 `/**`。支持常量字符串、常见的 `AntPathRequestMatcher` 和 MVC 匹配器。授权规则里的 `requestMatchers` 不参与选链。
- 同一应用按工厂方法的 `@Order` 升序选取[第一条匹配的链](https://docs.spring.io/spring-security/reference/servlet/architecture.html#servlet-securityfilterchain)。未指定时排在最后。例如测试样例中 `@Order(-2)` 的 `/books/**` 和 `@Order(10)` 的 `/books/new` 都会匹配，只有前者生效。
- 能确认应用已声明链时，会跳过带有 [@ConditionalOnDefaultWebSecurity](https://github.com/spring-projects/spring-boot/blob/v3.3.4/spring-boot-project/spring-boot-autoconfigure/src/main/java/org/springframework/boot/autoconfigure/security/DefaultWebSecurityCondition.java#L35-L43) 的默认配置。`list_routes` 仍保留这些声明。
- `security_chain` 表示静态可确定的选择，`registration` 是 Bean 名，`source`、`name` 和 `descriptor` 标识配置方法。重叠的同优先级链、Profile、自定义动态匹配器或缺少必要 HTTP 方法时，尚不能排除的备选链分别列在 `conditional_security_chains`。一次只会选择其中一条。

### 过滤器顺序

确定外层 `springSecurityFilterChain` 代理位置时，CLI 将安全链缩进显示在该 Filter 下，MCP 返回 `proxy_order`。未找到代理位置时单独显示安全链，不能据此确定它在其他 Servlet Filter 中的位置。

`security_chain.filters` 按显式过滤器在链内的相对执行顺序排列。`order` 从 1 开始，`registration_order` 保留源码注册次序。`mapping` 表示调用的方法，`anchor` 指向位置参照类。支持 `addFilterBefore`、`addFilterAfter`、`addFilterAt` 和具有已知位置的 `addFilter`，也可以参照此前已注册的自定义过滤器。

位置参照 [Spring Security 6.3.3 的 FilterOrderRegistration](https://github.com/spring-projects/spring-security/blob/6.3.3/config/src/main/java/org/springframework/security/config/annotation/web/builders/FilterOrderRegistration.java#L66-L115)。[addFilterAt 允许同一位置注册多个过滤器](https://github.com/spring-projects/spring-security/blob/6.3.3/config/src/main/java/org/springframework/security/config/annotation/web/builders/HttpSecurity.java#L3248-L3267)。同位置或无法解析顺序时，`filter_order_known` 为 false，CLI 用 `?`、MCP 用 `null` 标记不确定的位置。

`filter_scope="explicit"` 表示只列出显式注册。运行时由框架或自定义配置器自动安装的过滤器不在这个序列内。某个类用作 `anchor` 并不能证明该类的实例也在链中。静态匹配无法确认具体请求是否会走完整条链。

## Spring MVC 的 HandlerInterceptor

CLI 用 `routes --kind interceptor` 查看注册规则，用 `url /api/books/42 --method GET` 查看拦截器顺序。MCP 使用 `list_routes` 和 `match_url`，分别传入以下参数。

```json
{"kind":"interceptor","framework":"spring"}
```

```json
{"url":"/shop/api/books/42","context_path":"/shop","method":"GET"}
```

如果 DispatcherServlet 映射到 `/api/*`，示例请求的 Filter 匹配 `/api/books/42`，MVC 拦截器和 Controller 匹配 `/books/42`。下面这条 XML 注册会匹配该请求，访问 `/api/books/index` 时会跳过它。

```xml
<mvc:interceptors>
  <mvc:interceptor>
    <mvc:mapping path="/books/**"/>
    <mvc:exclude-mapping path="/books/index"/>
    <ref bean="bookInterceptor"/>
  </mvc:interceptor>
</mvc:interceptors>
```

- XML 支持内联 `bean`、`ref` 和别名。直接放在 `mvc:interceptors` 下的 `bean` 和 `ref` 匹配全部路径。显式声明的 [MappedInterceptor](https://docs.spring.io/spring-framework/docs/6.1.13/javadoc-api/org/springframework/web/servlet/handler/MappedInterceptor.html) 从构造参数读取包含路径、可选的排除路径和拦截器实现。
- Java 中每次 `registry.addInterceptor(...)` 产生一条记录。可在同一条调用链中配置 `addPathPatterns`、`excludePathPatterns` 和 `order`，也可保存到局部变量后继续配置。
- `include_patterns` 和 `exclude_patterns` 分别列出包含和排除规则。默认包含 `/**`，任意排除规则命中都会跳过该注册。列表中的 `path` 是首条包含规则，匹配结果中的 `path` 是实际命中的规则。同一注册命中多个包含规则只执行一次，重复注册同一个 Bean 则保留多个位置。

#### XML 与 Java 混合时的执行顺序

`match_url` 中的 `interceptors[].order` 是本次匹配的 `preHandle` 位置，从 1 开始。[Spring MVC 先检测 MappedInterceptor Bean，再初始化 Java 注册的拦截器](https://github.com/spring-projects/spring-framework/blob/v6.1.13/spring-webmvc/src/main/java/org/springframework/web/servlet/handler/AbstractHandlerMapping.java#L389-L432)。

1. [mvc:interceptors 生成的 Bean](https://github.com/spring-projects/spring-framework/blob/v6.1.13/spring-webmvc/src/main/java/org/springframework/web/servlet/config/InterceptorsBeanDefinitionParser.java#L41-L78) 和显式声明的 `MappedInterceptor` 按注册顺序执行。静态 `import` 在声明位置展开，单个 DispatcherServlet 的 `contextConfigLocation` 按文件列表顺序展开。MCP 返回 `order_source="xml"`、根配置 `xml_root` 和根配置内的 `registration_order`，CLI 显示 `xml_order`。
2. Java 注册按 [order(int)](https://docs.spring.io/spring-framework/docs/6.1.13/javadoc-api/org/springframework/web/servlet/config/annotation/InterceptorRegistration.html) 从小到大排列。`spring_order` 默认为 0，负值也只在 Java 组内生效。同值时依照配置类的 `@Order` 和方法内的 `registration_order` 排列。

`source` 指向声明所在的 XML 或配置类，`entry` 指向可解析的拦截器实现。多个独立 XML 文件加载先后未知、跨配置类无法定序或排序值运行时计算时，`interceptor_order_known` 为 false。CLI 用 `?`、MCP 用 `null` 标出不确定的位置。条件配置、动态路径、自定义匹配器、无法解析的 Bean 引用及未找到 MVC 处理器时的候选单列在 `conditional_interceptors`。

静态结果描述入站顺序。Filter 或 `preHandle` 可提前终止请求。正常完成时，`postHandle` 和 `afterCompletion` 按相反方向执行。详见 [Spring MVC 拦截器配置](https://docs.spring.io/spring-framework/reference/web/webmvc/mvc-config/interceptors.html)。

## Spring Boot 的 Servlet 和 Filter

用 `routes --framework spring-boot` 或 MCP 的 `list_routes` 查看注册声明。用 `url /books/42` 或 `match_url` 查看当前请求会匹配的 Filter 和 Servlet。查询转发请求时可传 `--dispatcher FORWARD` 或 `"dispatcher":"FORWARD"`。

```json
{"framework":"spring-boot","kind":"filter"}
```

索引读取构造器、`setFilter`、`setServlet`、`setName`、URL 映射的 set 和 add 系列方法、Servlet 名称和注册 Bean 绑定、`setDispatcherTypes`、`setMatchAfter` 及 `setEnabled(false)`。未指定绑定的 Filter 默认映射到 `/*`。Servlet 无显式映射时遵守构造器中的 `alwaysMapUrl`。只有名称绑定的 Filter 只会匹配当前请求选中的 Servlet。

| 结果字段 | 含义 |
|---|---|
| `order` | 匹配当前请求后，从 1 开始的 Filter 位置。无法确定时，MCP 返回 `null`，CLI 显示 `?` |
| `spring_order` 和 `order_source` | Spring 排序值和来源。同一组内数值小的先执行。来源有 `setOrder`、`@Order`、`default` 和 `unknown` |
| `match_after` | 在同一映射阶段中，`false` 排在描述文件的映射之前，`true` 排在之后 |
| `mapping_order` | 单个部署描述文件中的声明位置 |

按 [Spring Boot 的 Filter 排序规则](https://docs.spring.io/spring-boot/reference/web/servlet.html)，显式注册取注册 Bean 的 `setOrder`，未设置时为 `2147483647`。自动注册的 `@Component` 或 `@Bean` Filter 读取实现类上的 `@Order`。工厂方法上的 `@Order` 不设置 Filter 顺序。动态设置顺序或多个 Filter 同序时，应检查 `filter_order_known` 和各项的 `order`。

[Servlet 规范第 6.2.4 节](https://jakarta.ee/specifications/servlet/6.0/jakarta-servlet-spec-6.0)规定先执行 URL 映射，再执行按 Servlet 名称绑定的 Filter。两组分别应用上述排序，同一个注册只显示一次。即使按名称绑定的 Filter 的 `spring_order` 更小，它也会在 URL 映射之后执行。

带有 `@Profile`、`@Conditional`、常见 `@ConditionalOn…` 的声明和 Spring Boot 框架自动配置标为 `conditional=true`。匹配 URL 时，CLI 将这些候选单独列出，MCP 在 `conditional_filters` 和 `conditional_servlets` 中返回。它们不占用 `filters` 的序号，`filter_order_known` 只描述已列入 `filters` 的相对顺序。

默认分派类型按 Spring Boot 3.3 的行为推断。普通 Filter 为 `REQUEST`，可识别的 `OncePerRequestFilter` 默认注册所有分派类型。具体实现仍可能在运行时跳过一次分派。跨配置类注入、运行时选择的实现、条件 Bean 和自定义 `Ordered.getOrder()` 可能无法静态解析。

## 如何读结果

- `source` 是路由的声明或注册位置。若有 `entry`，可用它和 `jar` 调用 `get_class`。方法级结果可把 `owner`、`name`、`descriptor` 一起传给 `method_source`。
- `kind=handler` 可指向注解方法或解析出的 Lambda、方法引用。`kind=registration` 仅定位到安装路由的方法。代码注册的 `mapping` 标识框架 API，`registration` 给出注册方法和字节码偏移。Servlet 和 Filter 的 `registration` 是注册名称。
- `kind=proxy` 标记网关入站规则。`endpoint`、`view`、`resource` 分别标记服务端点、视图和资源。它们可能出现在 `match_url` 的 `controllers` 候选列表中。
- `match_url` 按应用分组。先选中 Servlet，再依次匹配 URL Filter 和按 Servlet 名称绑定的 Filter。单个描述文件内遵守 filter-mapping 的声明顺序。跨描述文件或注解无法确定相对次序时，`filter_order_known=false`，相应的 `order` 是 null。
- 可检查 `warnings` 了解配置解析失败、正则不兼容或多 ApplicationPath 等情况。单个配置文件上限为 8 MiB，单个输入条目的映射展开上限为 65,536 条。

静态匹配无法判断部署时启用的环境、完整的依赖注入结果、动态代理、运行时拼接或数据库下发的路径。
结果可能包含未启用的声明。仅能确定的路径和回调会被关联，不能据此认定请求一定会执行某个方法。
Java 正则的部分语法不受 Rust regex 支持。自定义注解、前缀和回调的跨输入绑定也可能不完整。
