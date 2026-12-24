package web;

// Compiled with javac --release 21 -proc:none -g:none against the framework APIs.
// The test JAR contains only these application classes in reverse name order.
@org.springframework.web.bind.annotation.RequestMapping(method=org.springframework.web.bind.annotation.RequestMethod.GET)
@interface BookGet { String value(); }

@jakarta.ws.rs.HttpMethod("REPORT")
@interface Report {}

@jakarta.ws.rs.ApplicationPath("/rest")
class CatalogApplication extends jakarta.ws.rs.core.Application {}

@jakarta.ws.rs.Path("books")
class Reports {
  @Report @jakarta.ws.rs.Path("{id}") public void report() {}
  @jakarta.ws.rs.GET public String all() { return ""; }
}

@org.springframework.web.bind.annotation.RestController
@org.springframework.web.bind.annotation.RequestMapping("/spring")
class Composed {
  @BookGet("/catalog/{id}") public void get() {}
}

@org.springframework.web.service.annotation.HttpExchange("/client")
interface RemoteClient {
  @org.springframework.web.service.annotation.GetExchange("/remote") void remote();
}

@org.springframework.web.bind.annotation.RestController
@org.springframework.web.service.annotation.HttpExchange("/local")
class LocalController {
  @org.springframework.web.service.annotation.GetExchange("/books") public void books() {}
}

@io.quarkus.vertx.web.RouteBase(path="/q")
class Reactive {
  @io.quarkus.vertx.web.Route(path="/books/:id", methods=io.quarkus.vertx.web.Route.HttpMethod.GET)
  public void get() {}
}

@com.linecorp.armeria.server.annotation.PathPrefix("/a")
class Annotated {
  @com.linecorp.armeria.server.annotation.Post("/items/{id}") public void post() {}
}

@io.jooby.annotation.Path("/jooby")
class JoobyController {
  @io.jooby.annotation.GET("/list") public void list() {}
}

@org.noear.solon.annotation.Mapping("/solon")
class SolonController {
  @org.noear.solon.annotation.Mapping("books") @org.noear.solon.annotation.Post public void books() {}
}

@org.nutz.mvc.annotation.At("/nutz")
class NutzController {
  @org.nutz.mvc.annotation.At("/book/?") @org.nutz.mvc.annotation.GET public void book() {}
}

@com.jfinal.core.Path("/jfinal")
class BooksController extends com.jfinal.core.Controller {
  public void index() {}
  public void create() {}
  @com.jfinal.core.NotAction public void skip() {}
  @com.jfinal.core.ActionKey("/lookup") public void search() {}
}

@com.vaadin.flow.router.Route("ui/:id")
@com.vaadin.flow.router.RouteAlias("home")
class BookView {}

class CatalogServlet extends jakarta.servlet.http.HttpServlet {}

class CatalogFilter implements jakarta.servlet.Filter {
  public void doFilter(jakarta.servlet.ServletRequest request, jakarta.servlet.ServletResponse response,
                       jakarta.servlet.FilterChain chain) {}
}

class WebRoutes {
  void nested(org.springframework.web.reactive.function.server.RouterFunctions.Builder builder) {
    builder.path("/store", b -> b.GET("/recent", WebRoutes::show));
    spark.Spark.path("/products", () -> spark.Spark.get("/popular", WebRoutes::show));
    io.javalin.apibuilder.ApiBuilder.path("admin", () -> io.javalin.apibuilder.ApiBuilder.get("catalog", WebRoutes::show));
  }

  void install(jakarta.servlet.ServletContext context) {
    context.addServlet("catalog", CatalogServlet.class).addMapping("/direct/*", "*.catalog");
    context.addFilter("pages", CatalogFilter.class).addMappingForServletNames(
      java.util.EnumSet.of(jakarta.servlet.DispatcherType.REQUEST, jakarta.servlet.DispatcherType.FORWARD), true, "catalog");
    context.addFilter("assets", CatalogFilter.class).addMappingForUrlPatterns(null, false, "/assets/*");
  }

  static void show(Object request) {}
  static String show(Object request, Object response) { return ""; }
  static String show(io.jooby.Context context) { return ""; }
  static reactor.core.publisher.Mono<org.springframework.web.reactive.function.server.ServerResponse>
      show(org.springframework.web.reactive.function.server.ServerRequest request) { return reactor.core.publisher.Mono.empty(); }
  static void show(io.helidon.webserver.http.ServerRequest request, io.helidon.webserver.http.ServerResponse response) {}
  void register(io.javalin.Javalin app, io.vertx.ext.web.Router router, io.undertow.server.RoutingHandler undertow,
                org.springframework.web.reactive.function.server.RouterFunctions.Builder builder,
                io.jooby.Router jooby, io.helidon.webserver.http.HttpRules rules, String unknown, io.javalin.http.Handler other,
                com.sun.net.httpserver.HttpServer jdk, ratpack.handling.Chain chain) throws Exception {
    app.get("/javalin/{id}", WebRoutes::show);
    app.post("/from-instance", other);
    app.get(unknown, other);
    spark.Spark.get("/spark/:id", WebRoutes::show);
    router.get("/vertx/:id").handler(WebRoutes::show);
    router.getWithRegex("/numbers/[0-9]+").handler(WebRoutes::show);
    router.route(io.vertx.core.http.HttpMethod.PUT, "/replace/:id").handler(WebRoutes::show);
    builder.GET("/functional/{id}", WebRoutes::show);
    org.springframework.web.reactive.function.server.RouterFunctions.route(
      org.springframework.web.reactive.function.server.RequestPredicates.POST("/reactive/{id}"), WebRoutes::show);
    undertow.get("/undertow/{id}", WebRoutes::show);
    jooby.put("/jooby/items/{id}", WebRoutes::show);
    rules.get("/helidon/{id}", WebRoutes::show);
    jdk.createContext("/jdk/", WebRoutes::show);
    chain.get("ratpack/:id", WebRoutes::show);
    java.util.Collections.emptyMap().get("/not-a-route");
  }
}
